#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt: the licenses and notices of the
third-party software a River Pilot build ships, which every build carries.

    scripts/third-party-notices.py [--app desktop|ios] OUT
    scripts/third-party-notices.py --app android --libraries LIST [--rust-library MANIFEST] OUT

It opens with River Pilot's own NOTICE, closes with its LICENSE, and between them
lists what the app's build ships.

The desktop app (the default), whose file river-pilot-daemon and river-pilot-installer
carry too:

Part 1, the Rust crates the desktop app (apps/desktop/src-tauri) links for
the release targets in about.toml. The app links river-pilot-daemon and
river-pilot-installer, so their crates are among its own; this script fails if it
stops linking them.

Part 2, the JavaScript packages: apps/desktop's production dependencies
(`pnpm licenses list --prod`), which the interface bundles, with each
package's license and NOTICE files. A package published without a license
file gets its repository's (`UPSTREAM_LICENSES`). Run `pnpm install` in
apps/desktop first.

The iPhone app (`--app ios`):

Part 1, the Rust crates its mobile library (crates/mobile-ffi) links for iOS
devices, and the uniffi_bindgen templates its generated Swift binding is
written from.

Part 2, the Swift packages apps/ios/RiverPilotKit/Package.resolved pins, each
with its repository's license and NOTICE files at the pinned revision, and
those of what it compiles in (`SWIFT_PACKAGES`).

The Android app (`--app android`), from the list of the libraries its
release build packages that its Gradle task `thirdPartyNotices` writes: each
library's license as its POM, or a parent POM, names it, with the license
and NOTICE files its AAR and jars carry. The Apache License 2.0 is complete
without a holder, so a library under it alone that carries no file gets the
license's text; one under a license that names a holder must carry its file,
or `MAVEN_UPSTREAM` pins its repository's. `MAVEN_SUPPLEMENTS` adds what a
library carries that its own files do not cover: code or data under another
license, or its repository's NOTICE. A POM that names several licenses may
mean a choice or that all apply; `MAVEN_CHOICES` records, for a library read
and found to offer a choice, the one River Pilot takes it under. Each entry of
these tables holds for the version it was read for; another version fails
until it is read again. With `--rust-library`, the release build packages
that Rust library for Android phones (`ANDROID_TARGETS`), and the file opens
with its crates and the uniffi_bindgen templates its generated Kotlin
binding is written from, as the iPhone app's does.

cargo about renders the Rust crates with scripts/third-party-notices.hbs,
and each crate's NOTICE file follows. Where cargo about cannot read a
crate's license file, it falls back to the license's standard text, which
drops the crate's copyright notice; this script fails then, until about.toml
clarifies the crate.

Every part accepts only the licenses in about.toml, which are deny.toml's,
and `EXCEPTIONS` below. The output is built at release time, not committed:
its texts name whoever their authors are.

No pinned input is read from the network. The upstream files the tables
below pin, and those about.toml's `git` clarifications pin, are kept in
scripts/notices-upstream, each named in its index.json with the URLs it was
taken from and checked against its SHA-256 every time it is read; one that
is missing or differs fails. cargo about runs `--offline`, with each `git`
clarification pointed at its kept copy, after `cargo fetch` has the crates
it reads. Only cargo about itself is downloaded, at a pinned version and
checked against its SHA-256, when the folder it is kept in
($RIVER_PILOT_CARGO_ABOUT_CACHE, or the Cargo target directory) does not hold it;
CI keeps that folder in its cache, keyed by `--cargo-about-key`, and fills
it with `--fetch-cargo-about` before it saves it.

    scripts/third-party-notices.py --vendor        fetch what a new pin needs
    scripts/third-party-notices.py --cargo-about-key
    scripts/third-party-notices.py --fetch-cargo-about
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import xml.etree.ElementTree as ElementTree
import zipfile
from pathlib import Path
from typing import Dict, List, NamedTuple, Optional, Tuple

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "apps" / "desktop"
DESKTOP_MANIFEST = DESKTOP / "src-tauri" / "Cargo.toml"
SYNC_FFI_MANIFEST = ROOT / "crates" / "mobile-ffi" / "Cargo.toml"
ANDROID = ROOT / "apps" / "android"
IOS = ROOT / "apps" / "ios"
# The pins SwiftPM resolves for RiverPilotKit, and those Xcode resolves for the
# app, which must agree.
SWIFT_RESOLVED = IOS / "RiverPilotKit" / "Package.resolved"
XCODE_RESOLVED = (
    IOS / "RiverPilot.xcodeproj" / "project.xcworkspace" / "xcshareddata" / "swiftpm" / "Package.resolved"
)
# What the iPhone app ships for: devices, not the simulator.
IOS_TARGETS = ["aarch64-apple-ios"]
# What the Android app ships its native library for: 64-bit and 32-bit ARM
# phones, and x86_64 for emulators and Chromebooks.
ANDROID_TARGETS = ["aarch64-linux-android", "armv7-linux-androideabi", "x86_64-linux-android"]
TEMPLATE = ROOT / "scripts" / "third-party-notices.hbs"
ABOUT = ROOT / "about.toml"
CARGO_LOCK = ROOT / "Cargo.lock"
# The upstream files the tables below and about.toml pin, kept here so that
# no build reads them from the network, and their index: for each file, its
# SHA-256 and the URLs it was taken from.
VENDORED = ROOT / "scripts" / "notices-upstream"
VENDORED_INDEX = "index.json"

CARGO_ABOUT_VERSION = "0.9.3"
# Each host's release archive and its SHA-256, as the release's .sha256
# files list them.
CARGO_ABOUT_ARCHIVES = {
    ("Darwin", "arm64"): (
        "aarch64-apple-darwin",
        "45520df8680978a6e7c4023ace0e3f311c73efc208cd68e5a7f4ed4822fa0349",
    ),
    ("Linux", "aarch64"): (
        "aarch64-unknown-linux-musl",
        "eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e",
    ),
    ("Linux", "x86_64"): (
        "x86_64-unknown-linux-musl",
        "3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4",
    ),
    ("Windows", "AMD64"): (
        "x86_64-pc-windows-msvc",
        "9e2942533ef1c592c4a70bdb384cae1550a3f5fc9ae40379b6662e3d2f16fe02",
    ),
    ("Windows", "ARM64"): (
        "aarch64-pc-windows-msvc",
        "f05a79c38eeffa45098091f6325682ef0801a1078b4e706e024585fa2bfb641b",
    ),
}

# The crates the desktop app links, whose own builds ship too.
LINKED_BY_DESKTOP = ("river-pilot-daemon", "river-pilot-installer")

# Packages whose package.json declares no license, by name and version: the
# license their license file grants, and words of that grant it must hold.
UNDECLARED = {
    ("khroma", "2.1.0"): ("MIT", "Permission is hereby granted, free of charge"),
}

# A license about.toml does not accept, allowed for one package alone.
EXCEPTIONS = {"elkjs": "EPL-2.0"}

# Where a package under a weak copyleft license has its source code, which
# its license requires telling recipients of the object code.
SOURCE_NOTES = {
    "elkjs": (
        "elkjs is distributed here in object code form under the Eclipse "
        "Public License 2.0: JavaScript compiled from the Java sources of the "
        "Eclipse Layout Kernel. Its source code is available at "
        "https://github.com/kieler/elkjs/tree/{version}, and that of the "
        "Eclipse Layout Kernel at https://github.com/eclipse-elk/elk."
    ),
}

# Packages published without a license file, by name and version: the
# license files of their source repository at the commit they were published
# from, each with its SHA-256. They are downloaded when the notices are
# built, and checked.
TAURI_PLUGINS = "https://raw.githubusercontent.com/tauri-apps/plugins-workspace"
TAURI_MIT = "89ff9689dcf9dd53968785d05a26f7898bb169dbfcada8d032b3e68cf0d55607"
TAURI_APACHE = "0cec06e0e55fbc3dc5cee4fca9b607f66cb8f4e4dbcf3b3c013594dd156732e9"


def tauri_plugin(commit: str, plugin: str) -> List[Tuple[str, str]]:
    return [
        (f"{TAURI_PLUGINS}/{commit}/plugins/{plugin}/LICENSE_MIT", TAURI_MIT),
        (f"{TAURI_PLUGINS}/{commit}/plugins/{plugin}/LICENSE_APACHE-2.0", TAURI_APACHE),
    ]


UPSTREAM_LICENSES = {
    # Tags clipboard-manager-js-v2.4.0, dialog-js-v2.8.0 and opener-js-v2.7.0.
    ("@tauri-apps/plugin-clipboard-manager", "2.4.0"): tauri_plugin(
        "a2364a5f216324439feedeb25b2db74e7b1eba90", "clipboard-manager"
    ),
    ("@tauri-apps/plugin-dialog", "2.8.0"): tauri_plugin(
        "a2364a5f216324439feedeb25b2db74e7b1eba90", "dialog"
    ),
    ("@tauri-apps/plugin-opener", "2.7.0"): tauri_plugin(
        "e51128438011755f9e7277bad29b8c0978cf281c", "opener"
    ),
    # Tag 6.0.0.
    ("remark-math", "6.0.0"): [
        (
            "https://raw.githubusercontent.com/remarkjs/remark-math/"
            "d5d0660b150810a535bbb07eac6cc96a4510aa24/license",
            "cb992262f361a5359e6771c28740d33c7041e15332ae8537fae40538992591a9",
        )
    ],
}

class SwiftFile(NamedTuple):
    # A path in the package's repository at its revision, or an https URL.
    path: str
    sha256: str
    # What the file is to the package, when its name does not say.
    note: str = ""
    # Only the first lines of it ship in the notices, when it is a data
    # file that opens with its notice; 0 for all of it.
    head: int = 0


class SwiftPackage(NamedTuple):
    location: str
    version: str
    revision: str
    license: str
    # Its license and NOTICE files, and those of what it compiles in.
    files: List[SwiftFile]


# The Unicode License v3, as the SPDX license list (v3.27.0) holds it.
UNICODE_3_0 = (
    "https://raw.githubusercontent.com/spdx/license-list-data/"
    "d46e94e2c78ceede1cfc63cfa0396472d2798d4c/text/Unicode-3.0.txt"
)

# The Swift packages the iPhone app links, as Package.resolved pins them,
# all of them and nothing else. A new pin, or one at another revision, fails
# until its files are read again.
SWIFT_PACKAGES = {
    "swift-markdown": SwiftPackage(
        location="https://github.com/swiftlang/swift-markdown.git",
        version="0.8.0",
        revision="3c6f9523da3a1ec2fd829673e472d95b8097a3b8",
        license="Apache-2.0",
        files=[
            SwiftFile("LICENSE.txt", "167beb36f181bd163c93c6feb45c68e5f9462fe1af55b278f7bfd1df20e673a3"),
            SwiftFile("NOTICE.txt", "ee7da43afcac4a52196a2141024573ec2ceb84b14e74dfed38522d94586fbc52"),
        ],
    ),
    # COPYING: cmark's BSD-2-Clause, and the MIT notices of the code it
    # derives from (houdini, utf8proc and others). Its case-folding table is
    # generated from Unicode's data, under Unicode's license.
    "swift-cmark": SwiftPackage(
        location="https://github.com/swiftlang/swift-cmark.git",
        version="0.9.0",
        revision="08ddb528923cc1a6527e02b7a1aee9e516ca749a",
        license="BSD-2-Clause AND MIT AND Unicode-3.0",
        files=[
            SwiftFile("COPYING", "c22e885f33b821bddb24cf007145e5540655b6c0f403e49e6c76a93c28e6d9a9"),
            SwiftFile(
                "data/CaseFolding.txt",
                "37d40cf8c2c35637f4a04e746814e1fc4eb764c272bed9238a87ee96a4866857",
                note="Unicode's data file that src/case_fold_switch.inc, which src/utf8.c "
                "includes, is generated from; its notice",
                head=5,
            ),
            SwiftFile(
                UNICODE_3_0,
                "f7db81051789b729fea528a63ec4c938fdcb93d9d61d97dc8cc2e9df6d47f2a1",
                note="the license under which Unicode, Inc. licenses its data files",
            ),
        ],
    ),
}

# License texts as the SPDX license list (v3.27.0) holds them, for a library
# that carries none of its own and whose license names no holder.
SPDX_TEXTS = {
    "Apache-2.0": (
        "https://raw.githubusercontent.com/spdx/license-list-data/"
        "d46e94e2c78ceede1cfc63cfa0396472d2798d4c/text/Apache-2.0.txt",
        "074e6e32c86a4c0ef8b3ed25b721ca23aca83df277cd88106ef7177c354615ff",
    ),
    "MPL-2.0": (
        "https://raw.githubusercontent.com/spdx/license-list-data/"
        "d46e94e2c78ceede1cfc63cfa0396472d2798d4c/text/MPL-2.0.txt",
        "66a3107d5ad6a058aab753eaac2047ccb2ed0e39465dd0fe5844da3e300d5172",
    ),
}

# How POMs name the licenses this script knows, by name or by URL, in
# lowercase; a license neither names fails until it is added here.
POM_LICENSES = {
    "Apache-2.0": (
        {"apache-2.0", "apache 2.0", "apache license, version 2.0", "the apache license, version 2.0",
         "the apache software license, version 2.0", "apache license 2.0"},
        {"apache.org/licenses/license-2.0", "apache.org/licenses/license-2.0.txt",
         "apache.org/licenses/license-2.0.html", "opensource.org/licenses/apache-2.0"},
    ),
    "BSD-2-Clause": ({"bsd-2-clause", "the bsd 2-clause license"}, {"opensource.org/licenses/bsd-2-clause"}),
    "BSD-3-Clause": ({"bsd-3-clause", "the bsd 3-clause license"}, {"opensource.org/licenses/bsd-3-clause"}),
    "MIT": ({"mit", "mit license", "the mit license"},
            {"opensource.org/licenses/mit", "opensource.org/licenses/mit-license.php"}),
}

# Libraries whose archives carry no license file though their license names
# a holder, by group and module: the version read, and its repository's
# license file at the release's tag, with its SHA-256.
MAVEN_UPSTREAM = {
    # Tag autolink-0.11.0.
    ("org.nibor.autolink", "autolink"): (
        "0.11.0",
        [
            (
                "https://raw.githubusercontent.com/robinst/autolink-java/"
                "09715b958ec942736e53ac4f3054f06acf91ed60/LICENSE",
                "2d7b0f54def673747d75e8399c26f313ac1ee3e00dc86d2c488ebd0b790bb022",
            )
        ],
    ),
}


class Supplement(NamedTuple):
    # Licenses besides the library's own that what it carries is under.
    licenses: List[str]
    note: str
    # Files that follow the note: a pinned URL and its SHA-256, or an SPDX
    # identifier for that license's text from SPDX_TEXTS.
    files: List[Tuple[str, str]]


KOTLIN_V2_2_20 = "https://raw.githubusercontent.com/JetBrains/kotlin/693c44ee79f62895a9b92bdd60fdd7a9bc29a975"
KOTLINX_COROUTINES_NOTICE = (
    "https://raw.githubusercontent.com/Kotlin/kotlinx.coroutines/"
    "d8d6f8f37978b8e202d93b34f23f101df9c5724d/license/NOTICE.txt",
    "421d45acbd92670b4131621a28fcbb41ba0b747d3a336cb13fca38c0685426c4",
)
KOTLINX_SERIALIZATION_NOTICE = (
    "https://raw.githubusercontent.com/Kotlin/kotlinx.serialization/"
    "d4d066d72a9f92f06c640be5a36a22f75d0d7659/license/NOTICE.txt",
    "ec77bba5c852830abfdefcdefbf4a22577ff4df79ec323a898d5100ca1d6f8d6",
)


def repository_notice(name: str, pin: Tuple[str, str]) -> Supplement:
    return Supplement([], f"The NOTICE file of {name}'s repository at this release:", [pin])


# What a library carries that its own files do not cover, by group and
# module: the version read, and the supplement.
MAVEN_SUPPLEMENTS = {
    ("com.squareup.okhttp3", "okhttp"): (
        "4.12.0",
        Supplement(
            ["MPL-2.0"],
            "okhttp carries okhttp3/internal/publicsuffix/publicsuffixes.gz, compiled from "
            "the Public Suffix List, which is distributed under the Mozilla Public License "
            "2.0. The list it was compiled from is at https://github.com/square/okhttp/blob/"
            "parent-4.12.0/okhttp/src/test/resources/okhttp3/internal/publicsuffix/"
            "public_suffix_list.dat",
            [("MPL-2.0", "")],
        ),
    ),
    # Its kotlin/time is derived from ThreeTen Backport (license/README.md at
    # tag v2.2.20), whose BSD license asks for its notice in binaries too.
    ("org.jetbrains.kotlin", "kotlin-stdlib"): (
        "2.2.20",
        Supplement(
            ["BSD-3-Clause"],
            "kotlin-stdlib carries code derived from others' (the Kotlin repository's "
            "license/README.md at tag v2.2.20): kotlin.time from ThreeTen Backport, "
            "Copyright (c) 2007-present, Stephen Colebourne & Michael Nascimento Santos, "
            "under the BSD 3-Clause License below; kotlin.collections from GWT, (C) "
            "2007-08 Google Inc., and its unsigned arithmetic from Guava, (C) 2011 The "
            "Guava Authors, both under the Apache License 2.0 above.",
            [(f"{KOTLIN_V2_2_20}/license/third_party/threetenbp_license.txt",
              "d1bc53b493a3ab387b42717ed5c4b1976a5048996f81154278100bff86d39331")],
        ),
    ),
    ("org.jetbrains.kotlinx", "kotlinx-coroutines-core-jvm"): (
        "1.9.0", repository_notice("kotlinx.coroutines", KOTLINX_COROUTINES_NOTICE)),
    ("org.jetbrains.kotlinx", "kotlinx-coroutines-android"): (
        "1.9.0", repository_notice("kotlinx.coroutines", KOTLINX_COROUTINES_NOTICE)),
    ("org.jetbrains.kotlinx", "kotlinx-serialization-core-jvm"): (
        "1.7.3", repository_notice("kotlinx.serialization", KOTLINX_SERIALIZATION_NOTICE)),
    ("org.jetbrains.kotlinx", "kotlinx-serialization-json-jvm"): (
        "1.7.3", repository_notice("kotlinx.serialization", KOTLINX_SERIALIZATION_NOTICE)),
}

# Libraries whose POM names several licenses as a choice, by group and
# module: the version read, and the license River Pilot takes it under, which the
# POM must name.
MAVEN_CHOICES = {
    # JNA, the runtime of the Kotlin binding uniffi_bindgen writes: its
    # LICENSE (in its jar) at 5.19.1 offers the LGPL 2.1 or later, or the Apache
    # License 2.0, at the licensee's choice.
    ("net.java.dev.jna", "jna"): ("5.19.1", "Apache-2.0"),
}

# The phone apps' bindings of their Rust library (the iPhone app's RiverPilotSync,
# the Android app's) are code uniffi_bindgen writes from its Swift and Kotlin
# templates, which are MPL-2.0.
UNIFFI_BINDGEN = "uniffi_bindgen"

# Licenses whose standard text leaves the copyright holder a placeholder.
# cargo about falls back to the standard text for a crate whose own license
# file it cannot read, which would drop the crate's copyright notice; such a
# crate needs a clarification in about.toml.
HOLDER_NAMED = {"BSD-2-Clause", "BSD-3-Clause", "ISC", "MIT", "Zlib"}

# Crates whose source repository grants their license without naming any
# copyright holder, so the standard text is all there is, by license, name
# and version: madsmtm/objc2's LICENSE.md licenses these under MIT, at the
# commit each was published from. A new version is read again.
NO_HOLDER = {
    ("MIT", "block2", "0.6.2"),  # b4167b582b2f75f9a1be75495c41b765344fd03c
    ("MIT", "objc2", "0.6.5"),  # d7d2fa23ceaa5e6096c923b081040e5d81b3b9df
    ("MIT", "objc2-encode", "4.1.0"),  # 8d214f5477365ffcbcbb7de058c86ed9a518efb7
    ("MIT", "objc2-foundation", "0.3.2"),  # 7b1abfd750a2cacaea71d6a56ecfb83cb7de560b
}

RULE = "=" * 80
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying)([-_.].*)?$", re.IGNORECASE)
NOTICE_FILE = re.compile(r"^notices?([-_.].*)?$", re.IGNORECASE)
# Files named like a license that hold code or metadata, not its text.
NOT_TEXT = {".cjs", ".js", ".json", ".map", ".mjs", ".spdx", ".ts"}


class Failure(Exception):
    """A dependency the notices cannot cover as it stands."""


class Package(NamedTuple):
    name: str
    version: str
    license: str
    source: str
    text: str


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--app",
        choices=sorted(APPS),
        default="desktop",
        help="the build whose notices to write (default: desktop)",
    )
    parser.add_argument(
        "--libraries",
        type=Path,
        help="with --app android: the libraries the Gradle task thirdPartyNotices lists",
    )
    parser.add_argument(
        "--rust-library",
        type=Path,
        help="with --app android: the Cargo.toml of the Rust library the release build packages",
    )
    parser.add_argument(
        "--vendor",
        action="store_true",
        help="keep every pinned upstream file in scripts/notices-upstream, downloading "
        "what is missing, and drop what nothing pins any more",
    )
    parser.add_argument(
        "--cargo-about-key",
        action="store_true",
        help="print the cache key of this host's pinned cargo-about",
    )
    parser.add_argument(
        "--fetch-cargo-about",
        action="store_true",
        help="put this host's pinned cargo-about archive, checked against its SHA-256, "
        "in $RIVER_PILOT_CARGO_ABOUT_CACHE, downloading it only when it is not there",
    )
    parser.add_argument("out", type=Path, nargs="?", help="the file to write")
    args = parser.parse_args()
    if args.vendor or args.cargo_about_key or args.fetch_cargo_about:
        try:
            if args.cargo_about_key:
                print(cargo_about_key())
            elif args.fetch_cargo_about:
                print(fetch_cargo_about())
            else:
                vendor()
        except Failure as failure:
            sys.exit(f"third-party-notices: {failure}")
        return
    if args.out is None:
        parser.error("the file to write is required")
    if (args.app == "android") != (args.libraries is not None):
        parser.error("--libraries goes with --app android, and --app android needs it")
    if args.rust_library is not None and args.app != "android":
        parser.error("--rust-library goes with --app android")
    try:
        text, summary = notices(args.app, args.libraries, args.rust_library)
    except Failure as failure:
        sys.exit(f"third-party-notices: {failure}")
    out = args.out.resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    partial = out.with_name(f".{out.name}.partial")
    partial.write_text(text, encoding="utf-8")
    partial.replace(out)
    print(f"Wrote {out}: {summary}, {len(text.encode()) // 1024} KiB")


def clarification_sources(
    about: str, manifest: Optional[Path] = None
) -> Dict[Tuple[str, str], List[str]]:
    """For each file about.toml clarifies a crate with from its repository,
    by crate and path, the URL of that file at the commit each version
    Cargo.lock resolves was published from, as cargo about would read it:
    the repository the crate names, at the commit its .cargo_vcs_info.json
    records. A clarified crate Cargo.lock does not resolve has none."""
    clarifications = git_clarifications(about)
    if not clarifications:
        return {}
    command = ["cargo", "metadata", "--locked", "--all-features", "--format-version", "1"]
    if manifest is not None:
        command += ["--manifest-path", str(manifest)]
    metadata = json.loads(run(command))
    sources: Dict[Tuple[str, str], List[str]] = {}
    for crate, path, _ in clarifications:
        urls = []
        for package in metadata["packages"]:
            if package["name"] != crate or package.get("source") is None:
                continue
            vcs = Path(package["manifest_path"]).parent / ".cargo_vcs_info.json"
            if not vcs.is_file():
                raise Failure(
                    f"{crate} {package['version']} was published without .cargo_vcs_info.json, "
                    "so the commit its about.toml clarification reads is unknown"
                )
            commit = json.loads(read_text(vcs))["git"]["sha1"]
            urls.append(raw_url(package["repository"] or "", commit, path))
        sources[(crate, path)] = sorted(set(urls))
    return sources


def clarification_pins() -> List[Tuple[str, str]]:
    """about.toml's `git` clarifications as (URL, SHA-256), for every
    version of each clarified crate any of the workspace's targets resolves."""
    about = ABOUT.read_text(encoding="utf-8")
    sources = clarification_sources(about)
    return sorted(
        (url, checksum)
        for crate, path, checksum in git_clarifications(about)
        for url in sources.get((crate, path), [])
    )


def vendored_name(url: str, digest: str, taken: Dict[str, dict]) -> str:
    """A file name for the copy of `url`: its repository and file name."""
    match = re.fullmatch(r"https://raw\.githubusercontent\.com/([\w.-]+)/([\w.-]+)/[0-9a-f]{40}/(.+)", url)
    name = f"{match.group(1)}-{match.group(2)}-{Path(match.group(3)).name}" if match else re.sub(r"[^\w.-]+", "-", url)[-80:]
    if name in taken and taken[name]["sha256"] != digest:
        name = f"{name}-{digest[:12]}"
    return name


def vendor() -> None:
    """Keeps every file the tables and about.toml pin: downloads what is not
    kept yet, checked against its SHA-256, adds a URL a kept file was also
    taken from, and drops files nothing pins any more."""
    pins = sorted(set(table_pins() + clarification_pins()))
    index = vendored_index()
    by_digest = {entry["sha256"]: name for name, entry in index.items()}
    wanted = set()
    VENDORED.mkdir(parents=True, exist_ok=True)
    for url, digest in pins:
        name = by_digest.get(digest)
        if name is None:
            name = vendored_name(url, digest, index)
            index[name] = {"sha256": digest, "urls": []}
            by_digest[digest] = name
        if url not in index[name]["urls"]:
            # A URL is trusted only once what it serves is checked: the file
            # downloaded from it must be the pinned one.
            with tempfile.TemporaryDirectory() as scratch:
                download(url, digest, Path(scratch) / "file")
            index[name]["urls"] = sorted({*index[name]["urls"], url})
            print(f"checked {url} for {name}")
        # A kept file that is missing or changed is downloaded again, checked.
        download(url, digest, VENDORED / name)
        wanted.add(name)
    for name in sorted(set(index) - wanted):
        (VENDORED / name).unlink(missing_ok=True)
        del index[name]
        print(f"dropped {name}, which nothing pins any more")
    (VENDORED / VENDORED_INDEX).write_text(json.dumps(index, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    # What a build reads: each pin from its kept copy, checked.
    for url, digest in pins:
        pinned(url, digest)
    print(f"{len(index)} files kept in {VENDORED.relative_to(ROOT)} for {len(pins)} pins")


def notices(app: str, libraries: Optional[Path] = None, rust_library: Optional[Path] = None) -> Tuple[str, str]:
    """The file for `app`, and what it covers in a few words."""
    accepted = accepted_licenses(ABOUT.read_text(encoding="utf-8"))
    if app == "android":
        assert libraries is not None
        listing = json.loads(read_text(libraries))
        maven = maven_packages(listing, accepted, ANDROID / "build" / "third-party-notices")
        java = js_entries(maven)
        summary = f"{len(maven)} Java and Kotlin libraries"
        if rust_library is None:
            middle = ["PART 1. JAVA AND KOTLIN LIBRARIES", *java]
        else:
            metadata = json.loads(
                run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"])
            )
            cache = Path(metadata["target_directory"]) / "third-party-notices"
            rust, crates = rust_part(rust_library, ANDROID_TARGETS, cache)
            rust.append(generated_binding(rust, "kotlin"))
            middle = [*rust, "PART 2. JAVA AND KOTLIN LIBRARIES", *java]
            summary = f"{crates} Rust crates, {summary}"
        parts = [
            clean(read_text(ROOT / "NOTICE")),
            header(app, rust=rust_library is not None),
            *middle,
            f"{RULE}\nRIVER_PILOT'S LICENSE (LICENSE)\n\n{clean(read_text(ROOT / 'LICENSE'))}",
        ]
        return "\n\n".join(parts) + "\n", summary
    metadata = json.loads(
        run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"])
    )
    cache = Path(metadata["target_directory"]) / "third-party-notices"
    if app == "desktop":
        check_desktop_links(metadata)
        rust, crates = rust_part(DESKTOP_MANIFEST, [], cache)
        packages = js_packages(accepted, cache)
        second = ["PART 2. JAVASCRIPT PACKAGES", *js_entries(packages)]
        summary = f"{crates} Rust crates, {len(packages)} JavaScript packages"
    else:
        rust, crates = rust_part(SYNC_FFI_MANIFEST, IOS_TARGETS, cache)
        rust.append(generated_binding(rust, "swift"))
        swift = swift_packages(accepted, cache)
        second = ["PART 2. SWIFT PACKAGES", *js_entries(swift)]
        summary = f"{crates} Rust crates, {len(swift)} Swift packages"
    parts = [clean(read_text(ROOT / "NOTICE")), header(app), *rust, *second]
    parts.append(f"{RULE}\nRIVER_PILOT'S LICENSE (LICENSE)\n\n{clean(read_text(ROOT / 'LICENSE'))}")
    return "\n\n".join(parts) + "\n", summary


def rust_part(manifest: Path, targets: List[str], cache: Path) -> Tuple[List[str], int]:
    """The Rust crates `manifest` links, for `targets` or about.toml's, and
    their NOTICE files; and how many crates there are."""
    with tempfile.TemporaryDirectory() as scratch:
        binary = cargo_about(cache, Path(scratch))
        rendered = Path(scratch) / "rust.txt"
        # cargo about reads each crate's license files from its source, which
        # `--offline` keeps it from downloading: the crates of every target
        # first, from the registry every build reads.
        run(["cargo", "fetch", "--locked", "--manifest-path", str(manifest)])
        about = ABOUT.read_text(encoding="utf-8")
        config = Path(scratch) / "about.toml"
        config.write_text(offline_about(about, clarification_sources(about, manifest)), encoding="utf-8")
        run(
            [
                str(binary),
                "generate",
                "--locked",
                "--offline",
                "--fail",
                "--config",
                str(config),
                "--manifest-path",
                str(manifest),
                # cargo-about takes one target per `--target`.
                *[argument for target in targets for argument in ("--target", target)],
                "--output-file",
                str(rendered),
                str(TEMPLATE),
            ]
        )
        rust, crates, standard = split_rendered(rendered.read_text(encoding="utf-8"))
    check_standard_texts(standard)
    parts = [rust.rstrip()]
    crate_notices = [
        (f"{name} {version}", notice)
        for name, version, root in crates
        for notice in notice_texts(root)
    ]
    if crate_notices:
        parts.append("NOTICE files of the crates above:")
        parts.extend(f"{RULE}\n{owner}\n\n{text}" for owner, text in crate_notices)
    return parts, len(crates)


# What each app's file says it covers, under its heading.
APPS = {
    "desktop": [
        "  Part 1. Rust crates: those the River Pilot desktop app, river-pilot-daemon and",
        "          river-pilot-installer link for Apple silicon Macs, Windows x86_64, and",
        "          Linux on aarch64 and x86_64.",
        "  Part 2. JavaScript packages: those the desktop app's interface bundles.",
    ],
    "ios": [
        "  Part 1. Rust crates: those the River Pilot iPhone app's sync library links",
        "          for iOS devices, and the code its Swift binding is generated from.",
        "  Part 2. Swift packages: those the iPhone app links.",
    ],
    "android": [
        "  Part 1. Java and Kotlin libraries: those the River Pilot Android app's release",
        "          build packages.",
    ],
}

# The Android app's file once its release build packages a Rust library.
ANDROID_WITH_RUST = [
    "  Part 1. Rust crates: those the River Pilot Android app's native library links",
    "          for Android phones, and the code its Kotlin binding is generated from.",
    "  Part 2. Java and Kotlin libraries: those the River Pilot Android app's release",
    "          build packages.",
]


def header(app: str, rust: bool = False) -> str:
    return "\n".join(
        [
            RULE,
            "THIRD-PARTY SOFTWARE IN THIS BUILD",
            "",
            "This build of River Pilot includes the third-party software below. Each",
            "entry names a license, the software released under that text of it,",
            "and the text itself, with any NOTICE file the software carries.",
            "",
            *(ANDROID_WITH_RUST if app == "android" and rust else APPS[app]),
            "",
            "River Pilot's own license, the LICENSE that NOTICE above names, closes the file.",
            RULE,
        ]
    )


def run(args: List[str], cwd: Path = ROOT) -> str:
    resolved = [shutil.which(args[0]) or args[0], *args[1:]]
    try:
        return subprocess.run(
            resolved,
            cwd=cwd,
            check=True,
            text=True,
            encoding="utf-8",
            stdout=subprocess.PIPE,
        ).stdout
    except FileNotFoundError as error:
        raise Failure(f"{args[0]} is not installed: {error}") from error
    except subprocess.CalledProcessError as error:
        raise Failure(f"{' '.join(args[:3])} failed with exit status {error.returncode}") from error


def accepted_licenses(about: str) -> List[str]:
    """about.toml's `accepted` list; the file keeps it as one plain array."""
    match = re.search(r"^accepted = \[(.*?)^\]", about, re.MULTILINE | re.DOTALL)
    if not match:
        raise Failure("about.toml has no `accepted = [...]` list")
    return re.findall(r'"([^"]+)"', match.group(1))


def check_desktop_links(metadata: dict) -> None:
    """Part 1 covers the daemon and installer through the desktop app, which
    must link them on every target with the features their own builds use."""
    desktop = next(
        (
            package
            for package in metadata["packages"]
            if Path(package["manifest_path"]) == DESKTOP_MANIFEST
        ),
        None,
    )
    if desktop is None:
        raise Failure(f"cargo metadata has no package at {DESKTOP_MANIFEST}")
    linked = {
        dependency["name"]
        for dependency in desktop["dependencies"]
        if dependency["kind"] is None
        and dependency["target"] is None
        and not dependency.get("optional", False)
        and dependency.get("uses_default_features", True)
    }
    missing = [name for name in LINKED_BY_DESKTOP if name not in linked]
    if missing:
        raise Failure(
            f"the desktop app no longer always links {', '.join(missing)} on every "
            "target with default features, so its crates no longer cover theirs; "
            "render their crates too"
        )


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url: str, expected: str, path: Path) -> Path:
    """`path`, downloaded from `url` unless it is there already, once its
    SHA-256 is `expected`. Only cargo about's archive, and `--vendor`, come
    here; a build reads every other pinned file from its kept copy (`pinned`)."""
    if path.is_file() and sha256(path) == expected:
        return path
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name(f".{path.name}.partial")
    run(["curl", "--fail", "--silent", "--show-error", "--location",
         "--retry", "3", "--output", str(partial), url])
    actual = sha256(partial)
    if actual != expected:
        partial.unlink()
        raise Failure(f"{url} has SHA-256 {actual}, not the pinned {expected}")
    partial.replace(path)
    return path


def vendored_index() -> Dict[str, dict]:
    """The kept files by name, each with its SHA-256 and the URLs it was
    taken from."""
    path = VENDORED / VENDORED_INDEX
    if not path.is_file():
        return {}
    index = json.loads(read_text(path))
    if not isinstance(index, dict) or not all(
        isinstance(entry, dict) and isinstance(entry.get("sha256"), str) and isinstance(entry.get("urls"), list)
        for entry in index.values()
    ):
        raise Failure(f"{path} is not an index of kept files with their sha256 and urls")
    return index


def pinned(url: Optional[str], expected: str) -> Path:
    """The kept copy of the file `url` names, once its SHA-256 is `expected`;
    without `url`, any kept file with that SHA-256. Nothing is downloaded: a
    file that is not kept, was kept from another URL, or has changed fails
    until `--vendor` keeps it again."""
    relative = VENDORED.relative_to(ROOT) if VENDORED.is_relative_to(ROOT) else VENDORED
    for name, entry in vendored_index().items():
        if entry["sha256"] != expected:
            continue
        if url is not None and url not in entry["urls"]:
            raise Failure(
                f"{relative}/{name} has SHA-256 {expected} but was not taken from {url}; "
                "run scripts/third-party-notices.py --vendor"
            )
        path = VENDORED / name
        if not path.is_file():
            raise Failure(f"{relative}/{name}, which its index names, is missing")
        actual = sha256(path)
        if actual != expected:
            raise Failure(f"{relative}/{name} has SHA-256 {actual}, not the pinned {expected}")
        return path
    raise Failure(
        f"{url or 'the file'} (SHA-256 {expected}) is not kept in {relative}; "
        "run scripts/third-party-notices.py --vendor"
    )


def table_pins() -> List[Tuple[str, str]]:
    """Every upstream file the tables in this script pin, as (URL, SHA-256)."""
    pins = [pin for files in UPSTREAM_LICENSES.values() for pin in files]
    pins += [
        (file.path if file.path.startswith("https://") else raw_url(package.location, package.revision, file.path), file.sha256)
        for package in SWIFT_PACKAGES.values()
        for file in package.files
    ]
    pins += list(SPDX_TEXTS.values())
    pins += [pin for _, files in MAVEN_UPSTREAM.values() for pin in files]
    pins += [
        pin
        for _, supplement in MAVEN_SUPPLEMENTS.values()
        for pin in supplement.files
        if pin[0] not in SPDX_TEXTS
    ]
    return sorted(set(pins))


GIT_CLARIFICATION = re.compile(
    r'^\[\[(?P<crate>[\w-]+)\.clarify\.git\]\]\npath = "(?P<path>[^"\n]+)"\nchecksum = "(?P<checksum>[0-9a-f]{64})"$',
    re.MULTILINE,
)


def code_lines(about: str) -> List[str]:
    """about.toml's lines that are not blank or wholly a comment."""
    return [line for line in about.split("\n") if line.strip() and not line.lstrip().startswith("#")]


def git_clarifications(about: str) -> List[Tuple[str, str, str]]:
    """about.toml's `git` clarifications: (crate, path in its repository,
    SHA-256). Each must be written exactly as `[[<crate>.clarify.git]]`,
    then its path, then its checksum, then the next table or the end of the
    file, so that it can be pointed at its kept copy. Checked the same way
    on every Python version: outside whole-line comments, the word `git`
    may appear only in those headers, and no backslash escape may spell a
    key, so a `git` clarification written any other way (a dotted or
    quoted key, an inline table, an escape) fails rather than reaching
    cargo about unrewritten. Where Python has tomllib (3.11 and newer) the
    parsed file must read the same, each entry holding nothing else."""
    lines = code_lines(about)
    if any("\\" in line for line in lines):
        raise Failure(
            "about.toml has a backslash outside a comment, which could spell a `git` "
            "clarification scripts/third-party-notices.py cannot see; write it without escapes"
        )
    found = []
    for index, line in enumerate(lines):
        if not re.search(r"\bgit\b", line):
            continue
        header = re.fullmatch(r"\[\[(?P<crate>[\w-]+)\.clarify\.git\]\]", line)
        path = re.fullmatch(r'path = "(?P<path>[^"\\]+)"', lines[index + 1]) if header and index + 1 < len(lines) else None
        checksum = (
            re.fullmatch(r'checksum = "(?P<checksum>[0-9a-f]{64})"', lines[index + 2])
            if path and index + 2 < len(lines)
            else None
        )
        after = lines[index + 3] if index + 3 < len(lines) else "["
        if not (header and path and checksum and after.startswith("[")):
            raise Failure(
                f"about.toml line {line.strip()!r}: a `git` clarification must be "
                "`[[<crate>.clarify.git]]` with only a path and a checksum, which "
                "scripts/third-party-notices.py points at its kept copy"
            )
        found.append((header["crate"], path["path"], checksum["checksum"]))
    if len(found) != len(GIT_CLARIFICATION.findall(about)):
        raise Failure("about.toml's `git` clarifications must each be a header, a path and a checksum, in that order")
    parsed = parse_toml(about)
    if parsed is not None:
        read = []
        for crate, entry in parsed.items():
            clarify = entry.get("clarify") if isinstance(entry, dict) else None
            for file in (clarify.get("git", []) if isinstance(clarify, dict) else []):
                if not isinstance(file, dict) or set(file) != {"path", "checksum"}:
                    raise Failure(f"about.toml's `git` clarification of {crate} holds more than a path and a checksum")
                read.append((crate, file["path"], file["checksum"]))
        if sorted(read) != sorted(found):
            raise Failure("about.toml's `git` clarifications read differently as TOML than as written")
    return found


def parse_toml(text: str) -> Optional[dict]:
    """`text` as TOML, where Python has a TOML parser (3.11 and newer)."""
    try:
        import tomllib
    except ImportError:
        return None
    try:
        return tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise Failure(f"about.toml is not valid TOML: {error}") from error


def offline_about(about: str, sources: Dict[Tuple[str, str], List[str]]) -> str:
    """about.toml with each `git` clarification, which cargo about would read
    from the crate's repository at the commit each resolved version was
    published from (`sources`), turned into a `files` one that reads its
    kept copy: the file kept from exactly those URLs, by the same SHA-256,
    with no network. A version whose file at its own commit is not kept
    (another release, or another repository) fails until `--vendor` checks
    that it is the pinned file, as cargo about would."""

    def kept(match: "re.Match[str]") -> str:
        urls = sources.get((match["crate"], match["path"]), [])
        paths = {pinned(url, match["checksum"]) for url in urls}
        if len(paths) > 1:
            raise Failure(f"about.toml's clarification of {match['crate']} reads {len(paths)} kept files")
        if not paths:
            # Cargo.lock resolves no version of it: cargo about never reads it.
            return match.group(0).replace(".clarify.git]]", ".clarify.files]]", 1).replace(
                f'path = "{match["path"]}"', "path = " + toml_string(str(VENDORED / "unused")), 1
            )
        return (
            f'[[{match["crate"]}.clarify.files]]\npath = {toml_string(str(paths.pop()))}\n'
            f'checksum = "{match["checksum"]}"'
        )

    found = git_clarifications(about)
    offline, rewritten = GIT_CLARIFICATION.subn(kept, about)
    # Every clarification validated above is rewritten, and no table header
    # names `git` any more; the kept copies' paths may (a checkout under
    # ~/git), so values are not searched.
    headers = [line for line in code_lines(offline) if line.lstrip().startswith("[")]
    if rewritten != len(found) or any(re.search(r"\bgit\b", line) for line in headers):
        raise Failure("about.toml still reads a crate's repository after pointing its clarifications at kept copies")
    return offline


def toml_string(text: str) -> str:
    """`text` as a TOML basic string, any Unicode kept as it is."""
    return json.dumps(text, ensure_ascii=False)


def cargo_about_store(cache: Path) -> Path:
    """Where cargo about's archive is kept: $RIVER_PILOT_CARGO_ABOUT_CACHE, which CI
    keeps in its cache, or the Cargo target directory's notices folder."""
    store = os.environ.get("RIVER_PILOT_CARGO_ABOUT_CACHE")
    return Path(store).expanduser() if store else cache


def cargo_about_pin() -> Tuple[str, str, str]:
    """This host's pinned cargo-about: its archive's name, URL and SHA-256."""
    host = (platform.system(), platform.machine())
    if host not in CARGO_ABOUT_ARCHIVES:
        raise Failure(f"no pinned cargo-about {CARGO_ABOUT_VERSION} build for {host}")
    triple, expected = CARGO_ABOUT_ARCHIVES[host]
    name = f"cargo-about-{CARGO_ABOUT_VERSION}-{triple}"
    url = (
        "https://github.com/EmbarkStudios/cargo-about/releases/download/"
        f"{CARGO_ABOUT_VERSION}/{name}.tar.gz"
    )
    return name, url, expected


def cargo_about_key() -> str:
    """The cache key of this host's pinned cargo-about: its version, build and
    SHA-256, so that a new pin is a new key."""
    name, _, expected = cargo_about_pin()
    return f"{name}-{expected}"


def fetch_cargo_about() -> Path:
    """The pinned cargo-about archive in $RIVER_PILOT_CARGO_ABOUT_CACHE, the folder
    CI keeps in its cache: checked against its SHA-256, and downloaded only
    when it is not there, so CI can save the folder before the notices run."""
    if not os.environ.get("RIVER_PILOT_CARGO_ABOUT_CACHE"):
        raise Failure("--fetch-cargo-about needs RIVER_PILOT_CARGO_ABOUT_CACHE, the folder to keep it in")
    name, url, expected = cargo_about_pin()
    return download(url, expected, cargo_about_store(Path()) / f"{name}.tar.gz")


def cargo_about(cache: Path, scratch: Path) -> Path:
    """The pinned cargo-about, from an archive checked against its SHA-256:
    the kept one (`cargo_about_store`), downloaded only when it is not kept."""
    name, url, expected = cargo_about_pin()
    archive = download(url, expected, cargo_about_store(cache) / f"{name}.tar.gz")
    exe = "cargo-about.exe" if platform.system() == "Windows" else "cargo-about"
    binary = scratch / exe
    with tarfile.open(archive) as tar:
        member = tar.extractfile(f"{name}/{exe}")
        if member is None:
            raise Failure(f"{archive} holds no {name}/{exe}")
        binary.write_bytes(member.read())
    if platform.system() != "Windows":
        binary.chmod(0o755)
    return binary


def split_rendered(
    rendered: str,
) -> Tuple[str, List[Tuple[str, str, Path]], List[Tuple[str, str, str]]]:
    """The template's output: the `@@ crate` lines, the `@@ standard` lines
    (license, crate, version), then the text that ships."""
    head, marker, body = rendered.partition("@@ notices\n")
    if not marker:
        raise Failure(f"{TEMPLATE.name} rendered no `@@ notices` marker")
    crates = []
    standard = []
    for line in head.splitlines():
        if not line.strip():
            continue
        fields = line.split(" ", 4)
        if len(fields) == 5 and fields[:2] == ["@@", "crate"]:
            crates.append((fields[2], fields[3], Path(fields[4]).parent))
        elif (
            len(fields) == 5
            and fields[:2] == ["@@", "standard"]
            and all(fields[2:])
            and " " not in fields[4]
        ):
            standard.append((fields[2], fields[3], fields[4]))
        else:
            raise Failure(f"{TEMPLATE.name} rendered an unexpected line: {line}")
    if not crates:
        raise Failure("cargo about found no crates")
    return clean(body), crates, standard


def check_standard_texts(standard: List[Tuple[str, str, str]]) -> None:
    """Fails for a crate whose copyright notice the standard text drops."""
    dropped = sorted(
        f"{name} {version} ({license})"
        for license, name, version in standard
        if license in HOLDER_NAMED and (license, name, version) not in NO_HOLDER
    )
    if dropped:
        raise Failure(
            "cargo about could not read the license file of "
            + ", ".join(dropped)
            + " and fell back to the license's standard text, which drops the "
            "copyright notice; clarify each in about.toml with its own license "
            "file, or its repository's at the commit it was published from"
        )


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def clean(text: str) -> str:
    """Unix line endings, no trailing spaces, no blank lines at either end."""
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").split("\n")]
    return "\n".join(lines).strip("\n")


def text_files(directory: Path, pattern: "re.Pattern[str]") -> List[Path]:
    return sorted(
        path
        for path in directory.iterdir()
        if path.is_file() and pattern.match(path.name) and path.suffix.lower() not in NOT_TEXT
    )


def notice_texts(directory: Path) -> List[str]:
    return [
        clean(read_text(path))
        for path in text_files(directory, NOTICE_FILE)
        if clean(read_text(path))
    ]


def allowed(expression: str, accepted: List[str]) -> bool:
    """Whether an SPDX expression of ORs of ANDs offers a licence `accepted`
    holds. Nested parentheses are left for a person to read."""
    expression = expression.strip()
    while expression.startswith("(") and expression.endswith(")"):
        expression = expression[1:-1].strip()
    if not expression or "(" in expression or ")" in expression:
        return False
    return any(
        all(term in accepted for term in re.split(r"\s+AND\s+", alternative))
        for alternative in re.split(r"\s+OR\s+", expression)
    )


def repository(manifest: dict) -> str:
    """The package's source repository or home page, as a web address."""
    source = manifest.get("repository") or manifest.get("homepage") or ""
    if isinstance(source, dict):
        source = source.get("url", "")
    source = source.strip()
    match = re.fullmatch(r"(?:github:)?([\w.-]+/[\w.-]+)", source)
    if match:
        return f"https://github.com/{match.group(1)}"
    source = re.sub(r"^git\+", "", source)
    source = re.sub(r"^git://", "https://", source)
    source = re.sub(r"^git@github\.com:", "https://github.com/", source)
    return re.sub(r"\.git$", "", source)


def js_package(path: Path, declared: str, accepted: List[str], cache: Path) -> Package:
    manifest = json.loads(read_text(path / "package.json"))
    name, version = manifest["name"], manifest["version"]
    licenses = [(file.name, clean(read_text(file))) for file in text_files(path, LICENSE_FILE)]
    licenses = [(file, text) for file, text in licenses if text]
    expression = declared
    if declared == "Unknown":
        if (name, version) not in UNDECLARED:
            raise Failure(
                f"{name} {version} declares no license; read its license file and "
                "add what it grants to UNDECLARED in scripts/third-party-notices.py"
            )
        expression, grant = UNDECLARED[(name, version)]
        if not any(grant in text for _, text in licenses):
            raise Failure(f"{name} {version}'s license file no longer says {grant!r}")
    if not allowed(expression, accepted) and EXCEPTIONS.get(name) != expression:
        raise Failure(
            f"{name} {version} is licensed {expression}, which about.toml does not "
            "accept; a new license needs a review before it ships"
        )
    upstream = not licenses and (name, version) in UPSTREAM_LICENSES
    if upstream:
        licenses = [
            (url, clean(read_text(pinned(url, digest))))
            for url, digest in UPSTREAM_LICENSES[(name, version)]
        ]
    if not licenses:
        raise Failure(
            f"{name} {version} ({expression}) carries no license file; add its source "
            "repository's, at the commit it was published from, to UPSTREAM_LICENSES "
            "in scripts/third-party-notices.py"
        )
    # Each file is named when there are several, and by where it came from
    # when the package carries none of its own.
    if len(licenses) == 1 and not upstream:
        text = licenses[0][1]
    else:
        text = "\n\n".join(f"{file}:\n\n{body}" for file, body in licenses)
    for notice in notice_texts(path):
        text += f"\n\nNOTICE:\n\n{notice}"
    if name in SOURCE_NOTES:
        note = SOURCE_NOTES[name].format(version=version)
        text = textwrap.fill(note, 72, break_on_hyphens=False, break_long_words=False) + "\n\n" + text
    return Package(name, version, expression, repository(manifest), text)


def js_packages(accepted: List[str], cache: Path) -> List[Package]:
    if not (DESKTOP / "node_modules").is_dir():
        raise Failure("apps/desktop has no node_modules; run pnpm install --frozen-lockfile there first")
    manager = json.loads(read_text(DESKTOP / "package.json"))["packageManager"]
    listing: Dict[str, List[dict]] = json.loads(
        run(["npx", "--yes", manager, "licenses", "list", "--prod", "--json"], cwd=DESKTOP)
    )
    packages = {}
    for declared, entries in listing.items():
        for entry in entries:
            for path in entry["paths"]:
                package = js_package(Path(path), declared, accepted, cache)
                packages[(package.name, package.version)] = package
    if not packages:
        raise Failure("pnpm listed no production packages")
    return [packages[key] for key in sorted(packages)]


def raw_url(location: str, revision: str, path: str) -> str:
    """A file of a GitHub repository at a revision."""
    match = re.fullmatch(r"https://github\.com/([\w.-]+/[\w.-]+?)(?:\.git)?", location)
    if not match:
        raise Failure(f"{location} is not a GitHub repository")
    return f"https://raw.githubusercontent.com/{match.group(1)}/{revision}/{path}"


def resolved_pins(path: Path) -> Dict[str, dict]:
    """A Package.resolved's pins by identity: source-control pins only, each
    once."""
    pins = json.loads(read_text(path)).get("pins")
    if not isinstance(pins, list):
        raise Failure(f"{path} holds no pins")
    by_identity: Dict[str, dict] = {}
    for pin in pins:
        identity = pin.get("identity")
        if pin.get("kind") != "remoteSourceControl":
            raise Failure(f"{path} pins {identity} as {pin.get('kind')}, not from source control")
        if identity in by_identity:
            raise Failure(f"{path} pins {identity} twice")
        by_identity[identity] = pin
    return by_identity


def swift_file_text(package: SwiftPackage, file: SwiftFile, cache: Path) -> Tuple[str, str]:
    """A file's label in the notices, and the text of it that ships."""
    url = file.path if file.path.startswith("https://") else raw_url(package.location, package.revision, file.path)
    text = clean(read_text(pinned(url, file.sha256)))
    label = file.path
    if file.head:
        text = "\n".join(text.split("\n")[: file.head])
        label += f" (its first {file.head} lines)"
    if file.note:
        label += f", {file.note}"
    return label, text


def swift_packages(accepted: List[str], cache: Path) -> List[Package]:
    """The Swift packages the iPhone app links, with their files."""
    pins = resolved_pins(SWIFT_RESOLVED)
    if resolved_pins(XCODE_RESOLVED) != pins:
        raise Failure(
            f"The {XCODE_RESOLVED.name} files of the app ({XCODE_RESOLVED}) and of RiverPilotKit "
            f"({SWIFT_RESOLVED}) pin different packages; resolve them again"
        )
    packages = []
    for identity in sorted(set(pins) | set(SWIFT_PACKAGES)):
        known = SWIFT_PACKAGES.get(identity)
        pin = pins.get(identity)
        state = (pin or {}).get("state", {})
        if (
            known is None
            or pin is None
            or pin.get("location") != known.location
            or state.get("revision") != known.revision
            or state.get("version") != known.version
        ):
            raise Failure(
                f"Package.resolved pins {identity} {state.get('version')} at "
                f"{state.get('revision')}, and SWIFT_PACKAGES in scripts/third-party-notices.py "
                f"names {known.version + ' at ' + known.revision if known else 'nothing'} for it; "
                "read the license and NOTICE files of what the app links and pin them there"
            )
        if not allowed(known.license, accepted):
            raise Failure(f"{identity} is licensed {known.license}, which about.toml does not accept")
        files = [swift_file_text(known, file, cache) for file in known.files]
        text = "\n\n".join(
            textwrap.fill(f"{label}:", 72, break_on_hyphens=False, break_long_words=False) + f"\n\n{body}"
            for label, body in files
        )
        source = re.sub(r"\.git$", "", known.location)
        packages.append(Package(identity, known.version, known.license, source, text))
    if not packages:
        raise Failure(f"{SWIFT_RESOLVED} pins no packages")
    return packages


def locked_version(name: str) -> str:
    """The one version of a crate Cargo.lock holds."""
    versions = re.findall(
        rf'^\[\[package\]\]\nname = "{re.escape(name)}"\nversion = "([^"]+)"',
        read_text(CARGO_LOCK),
        re.MULTILINE,
    )
    if len(versions) != 1:
        raise Failure(f"Cargo.lock holds {len(versions)} versions of {name}, not one")
    return versions[0]


# What each phone app's generated binding is, as its note names it.
BINDINGS = {
    "swift": "The Swift binding of the sync library that the iPhone app compiles (RiverPilotSync, written by crates/sync-bindgen)",
    "kotlin": "The Kotlin binding of the native library that the Android app compiles",
}


def generated_binding(rust: List[str], language: str) -> str:
    """What a phone app's generated binding (`language`, as uniffi_bindgen
    names its templates) is made from: Part 1 carries the MPL-2.0 text it
    refers to, through the uniffi crates."""
    if not any("Mozilla Public License Version 2.0" in part for part in rust):
        raise Failure("Part 1 carries no Mozilla Public License 2.0 text for the generated binding to refer to")
    version = locked_version(UNIFFI_BINDGEN)
    runtime = locked_version("uniffi")
    if runtime != version:
        raise Failure(
            f"Cargo.lock holds uniffi {runtime} but uniffi_bindgen {version}; the binding "
            "must be generated by the uniffi the sync library links"
        )
    note = (
        f"{BINDINGS[language]} is generated by "
        f"uniffi_bindgen {version} from its {language.capitalize()} templates, and so carries their "
        "code, which is distributed here under the Mozilla Public License 2.0, "
        "whose text is above, with the uniffi crates. Their source code is at "
        f"https://crates.io/crates/uniffi_bindgen/{version}, and the templates at "
        f"https://github.com/mozilla/uniffi-rs/tree/v{version}/uniffi_bindgen/src/bindings/{language}/templates."
    )
    return (
        f"{RULE}\nGenerated code: Mozilla Public License 2.0\n\nUsed by:\n"
        f"  uniffi_bindgen {version} (https://github.com/mozilla/uniffi-rs)\n\n"
        + textwrap.fill(note, 72, break_on_hyphens=False, break_long_words=False)
    )


def pom_children(element: ElementTree.Element, path: str) -> List[ElementTree.Element]:
    """`element`'s descendants along `path`, a slash-separated list of tag
    names, in or out of the POM namespace."""
    found = [element]
    for name in path.split("/"):
        found = [child for parent in found for child in parent if child.tag.split("}")[-1] == name]
    return found


def pom_text(element: ElementTree.Element, path: str) -> str:
    found = pom_children(element, path)
    return (found[0].text or "").strip() if found else ""


def pom_parent(pom: str) -> str:
    """The parent a POM names, as group:module:version, or ""."""
    root = ElementTree.parse(pom).getroot()
    fields = [pom_text(root, f"parent/{name}") for name in ("groupId", "artifactId", "version")]
    return ":".join(fields) if all(fields) else ""


def pom_chain(coordinate: str, poms: Dict[str, str]) -> List[str]:
    """The POM of `coordinate` and those of the parents it inherits from,
    nearest first, from `poms` by coordinate. It ends at a POM without a
    parent, a parent the build could not resolve, or a parent already in the
    chain."""
    chain: List[str] = []
    seen = set()
    while coordinate and coordinate not in seen and coordinate in poms:
        seen.add(coordinate)
        chain.append(poms[coordinate])
        coordinate = pom_parent(poms[coordinate])
    return chain


def pom_licenses(poms: List[str]) -> List[Tuple[str, str]]:
    """The licenses the nearest POM that names any names, as name and URL."""
    for pom in poms:
        root = ElementTree.parse(pom).getroot()
        licenses = [(pom_text(entry, "name"), pom_text(entry, "url")) for entry in pom_children(root, "licenses/license")]
        if licenses:
            return licenses
    return []


def pom_source(poms: List[str]) -> str:
    """Where the nearest POM that says so says the library's code is."""
    for pom in poms:
        root = ElementTree.parse(pom).getroot()
        for path in ("scm/url", "url"):
            source = pom_text(root, path)
            if source.startswith("https://") or source.startswith("http://"):
                return source
    return ""


def spdx_of(name: str, url: str) -> str:
    """The SPDX identifier of a license a POM names, by its name or its URL,
    or "" if neither is known. A name and a URL that disagree fail."""
    folded = name.strip().lower()
    address = re.sub(r"^https?://(www\.)?", "", url.strip().lower()).rstrip("/")
    by_name = next((spdx for spdx, (names, _) in POM_LICENSES.items() if folded in names), "")
    by_url = next((spdx for spdx, (_, urls) in POM_LICENSES.items() if address in urls), "")
    if by_name and by_url and by_name != by_url:
        raise Failure(f"a POM names the license {name!r}, {by_name}, at {url}, which is {by_url}")
    return by_name or by_url


def archive_texts(archives: List[str]) -> Tuple[List[Tuple[str, str]], List[Tuple[str, str]]]:
    """The license and the NOTICE files in `archives` (an AAR and its jars, or
    a jar), anywhere in them, as path and text; each text once."""
    licenses: List[Tuple[str, str]] = []
    notices_found: List[Tuple[str, str]] = []
    seen = set()
    for archive_path in archives:
        with zipfile.ZipFile(archive_path) as archive:
            for entry in sorted(archive.namelist()):
                name = entry.rsplit("/", 1)[-1]
                if entry.endswith("/") or Path(name).suffix.lower() in NOT_TEXT:
                    continue
                kind = licenses if LICENSE_FILE.match(name) else notices_found if NOTICE_FILE.match(name) else None
                if kind is None:
                    continue
                text = clean(archive.read(entry).decode("utf-8", errors="replace"))
                if text and text not in seen:
                    seen.add(text)
                    kind.append((entry, text))
    return licenses, notices_found


def reviewed(table: dict, group: str, module: str, version: str, name: str):
    """A table's entry for a library at the version it was read for; another
    version of a library the table names fails."""
    entry = table.get((group, module))
    if entry is None:
        return None
    known, value = entry
    if known != version:
        raise Failure(
            f"{name} in scripts/third-party-notices.py holds {group}:{module} {known}, and the "
            f"release build packages {version}; read what {version} carries and update it"
        )
    return value


def spdx_text(license: str, cache: Path) -> str:
    url, digest = SPDX_TEXTS[license]
    return clean(read_text(pinned(url, digest)))


def maven_package(library: dict, accepted: List[str], cache: Path) -> Package:
    """One library of the Android app, with what of it ships."""
    group, module, version = library["group"], library["module"], library["version"]
    named = pom_licenses(library["poms"])
    if not named:
        raise Failure(f"{group}:{module}:{version} names no license in its POM or its parents'")
    choice = reviewed(MAVEN_CHOICES, group, module, version, "MAVEN_CHOICES")
    offered = ", ".join(name for name, _ in named)
    if choice is not None:
        chosen = [(name, url) for name, url in named if spdx_of(name, url) == choice]
        if len(named) < 2 or len(chosen) != 1:
            raise Failure(
                f"MAVEN_CHOICES in scripts/third-party-notices.py takes {group}:{module}:{version} under "
                f"{choice}, and its POM names {offered}; read its license again"
            )
        named = chosen
    if len(named) > 1:
        raise Failure(
            f"{group}:{module}:{version} names {len(named)} licenses in its POM, which does not "
            "say whether they are a choice or all apply; read its license and decide"
        )
    name, url = named[0]
    license = spdx_of(name, url)
    if not license:
        raise Failure(
            f"{group}:{module}:{version} is licensed {name!r} ({url}), which POM_LICENSES in "
            "scripts/third-party-notices.py does not know; a new license needs a review before it ships"
        )
    supplement = reviewed(MAVEN_SUPPLEMENTS, group, module, version, "MAVEN_SUPPLEMENTS")
    licenses = [license, *(supplement.licenses if supplement else [])]
    for spdx in licenses:
        if spdx not in accepted:
            raise Failure(f"{group}:{module}:{version} carries {spdx} code or data, which about.toml does not accept")
    files, notice_files = archive_texts(library["archives"])
    upstream = reviewed(MAVEN_UPSTREAM, group, module, version, "MAVEN_UPSTREAM")
    if not files and upstream:
        files = [
            (url, clean(read_text(pinned(url, digest))))
            for url, digest in upstream
        ]
    if files:
        text = "\n\n".join(f"{path}:\n\n{body}" for path, body in files) if len(files) > 1 else files[0][1]
    elif license == "Apache-2.0":
        text = spdx_text("Apache-2.0", cache)
    else:
        raise Failure(
            f"{group}:{module}:{version} ({license}) carries no license file; add its "
            "repository's, at the release's tag, to MAVEN_UPSTREAM in scripts/third-party-notices.py"
        )
    for path, body in notice_files:
        text += f"\n\n{path}:\n\n{body}"
    if choice is not None:
        # The library's own files may only say that it offers a choice: the text of the license
        # chosen follows, as the license asks.
        note = f"{group}:{module} is offered under a choice of licenses ({offered}); River Pilot distributes it under {choice}:"
        text += "\n\n" + textwrap.fill(note, 72, break_on_hyphens=False, break_long_words=False)
        text += "\n\n" + spdx_text(choice, cache)
    if supplement:
        text += "\n\n" + textwrap.fill(supplement.note, 72, break_on_hyphens=False, break_long_words=False)
        for source, digest in supplement.files:
            if source in SPDX_TEXTS:
                body = spdx_text(source, cache)
            else:
                body = clean(read_text(pinned(source, digest)))
            text += f"\n\n{body}"
    return Package(f"{group}:{module}", version, " AND ".join(licenses), pom_source(library["poms"]), text)


def maven_packages(listing: dict, accepted: List[str], cache: Path) -> List[Package]:
    """The Android app's libraries, from the Gradle task's listing: each
    library with its archives, and the POMs by coordinate."""
    libraries = listing.get("libraries") or []
    if not libraries:
        raise Failure("the Android app's release build lists no libraries")
    poms = listing.get("poms") or {}
    packages = [
        maven_package(
            {**library, "poms": pom_chain(f"{library['group']}:{library['module']}:{library['version']}", poms)},
            accepted,
            cache,
        )
        for library in libraries
    ]
    return sorted(packages, key=lambda package: (package.name, package.version))


def js_entries(packages: List[Package]) -> List[str]:
    """One entry per distinct text, as cargo about groups crates."""
    groups: Dict[str, List[Package]] = {}
    for package in packages:
        groups.setdefault(package.text, []).append(package)
    entries = []
    for text, users in groups.items():
        licenses = ", ".join(sorted({package.license for package in users}))
        used_by = "\n".join(
            f"  {package.name} {package.version}"
            + (f" ({package.source})" if package.source else "")
            for package in users
        )
        entries.append(f"{RULE}\n{licenses}\n\nUsed by:\n{used_by}\n\n{text}")
    return entries


if __name__ == "__main__":
    main()
