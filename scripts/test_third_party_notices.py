import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import tarfile
import tempfile
import tomllib
import zipfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
spec = importlib.util.spec_from_file_location("notices", SCRIPTS / "third-party-notices.py")
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)

MIT = "MIT License\n\nCopyright (c) 2020 Someone\n\nPermission is hereby granted, free of charge, ..."
ACCEPTED = notices.accepted_licenses((ROOT / "about.toml").read_text())


class ThirdPartyNoticesTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="river-pilot notices-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.cache = self.root / "cache"

    @contextlib.contextmanager
    def kept(self, served, tampered=()):
        """scripts/notices-upstream as holding `served` (URL: text), the
        texts at `tampered` changed after they were kept, and no command
        allowed to run: a build reads every pinned file from its kept copy,
        never from the network."""
        vendored = self.root / "notices-upstream"
        vendored.mkdir(exist_ok=True)
        index = {}
        for number, (url, text) in enumerate(served.items()):
            name = f"kept-{number}"
            index[name] = {"sha256": hashlib.sha256(text.encode()).hexdigest(), "urls": [url]}
            (vendored / name).write_text(text + ("changed" if url in tampered else ""))
        (vendored / "index.json").write_text(json.dumps(index))
        with mock.patch.object(notices, "VENDORED", vendored), \
                mock.patch.object(notices, "run", side_effect=AssertionError("a command ran")):
            yield vendored

    def package(self, name, files, version="1.0.0", **manifest):
        path = self.root / name.replace("/", "+") / version
        path.mkdir(parents=True)
        (path / "package.json").write_text(
            json.dumps({"name": name, "version": version, **manifest})
        )
        for file, text in files.items():
            (path / file).write_text(text)
        return path

    def test_about_accepts_exactly_what_deny_allows(self):
        deny = tomllib.loads((ROOT / "deny.toml").read_text())
        about = tomllib.loads((ROOT / "about.toml").read_text())
        assert about["accepted"] == deny["licenses"]["allow"]
        assert ACCEPTED == about["accepted"]
        assert about["ignore-dev-dependencies"] is True

    def test_cargo_about_is_pinned_for_every_host_that_builds_a_release(self):
        hosts = set(notices.CARGO_ABOUT_ARCHIVES)
        # The Mac that builds River Pilot.app, and Linux runners and VMs.
        assert {("Darwin", "arm64"), ("Linux", "x86_64"), ("Linux", "aarch64")} <= hosts
        for triple, digest in notices.CARGO_ABOUT_ARCHIVES.values():
            assert len(digest) == 64 and int(digest, 16) >= 0, triple

    def test_cargo_about_refuses_an_archive_that_does_not_match_its_pin(self):
        host = ("Linux", "x86_64")
        triple, _ = notices.CARGO_ABOUT_ARCHIVES[host]
        name = f"cargo-about-{notices.CARGO_ABOUT_VERSION}-{triple}"
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w:gz") as tar:
            binary = b"#!/bin/sh\necho cargo-about\n"
            info = tarfile.TarInfo(f"{name}/cargo-about")
            info.size = len(binary)
            tar.addfile(info, io.BytesIO(binary))
        payload = archive.getvalue()

        def download(args, cwd=None):
            Path(args[args.index("--output") + 1]).write_bytes(payload)
            return ""

        cache, scratch = self.root / "cache", self.root / "scratch"
        scratch.mkdir()
        with mock.patch.object(notices.platform, "system", return_value=host[0]), \
                mock.patch.object(notices.platform, "machine", return_value=host[1]), \
                mock.patch.object(notices, "run", side_effect=download):
            with self.assertRaisesRegex(notices.Failure, "not the pinned"):
                notices.cargo_about(cache, scratch)
            assert list(cache.iterdir()) == []
            # The archive it pins is the one it runs, and the cache serves it after.
            pinned = {host: (triple, hashlib.sha256(payload).hexdigest())}
            with mock.patch.dict(notices.CARGO_ABOUT_ARCHIVES, pinned):
                assert notices.cargo_about(cache, scratch).read_bytes() == binary
                (scratch / "cargo-about").unlink()
                assert notices.cargo_about(cache, scratch).read_bytes() == binary
            assert notices.run.call_count == 2

    def test_fetch_puts_the_archive_where_ci_saves_it_and_downloads_only_a_miss(self):
        host = ("Linux", "x86_64")
        triple, _ = notices.CARGO_ABOUT_ARCHIVES[host]
        name = f"cargo-about-{notices.CARGO_ABOUT_VERSION}-{triple}"
        payload = b"the pinned archive"
        pinned = {host: (triple, hashlib.sha256(payload).hexdigest())}

        def download(args, cwd=None):
            Path(args[args.index("--output") + 1]).write_bytes(payload)
            return ""

        store = self.root / "ci-cache"
        with mock.patch.object(notices.platform, "system", return_value=host[0]), \
                mock.patch.object(notices.platform, "machine", return_value=host[1]), \
                mock.patch.dict(notices.CARGO_ABOUT_ARCHIVES, pinned), \
                mock.patch.object(notices, "run", side_effect=download):
            with mock.patch.dict(os.environ, {"RIVER_PILOT_CARGO_ABOUT_CACHE": ""}):
                with self.assertRaisesRegex(notices.Failure, "needs RIVER_PILOT_CARGO_ABOUT_CACHE"):
                    notices.fetch_cargo_about()
            with mock.patch.dict(os.environ, {"RIVER_PILOT_CARGO_ABOUT_CACHE": str(store)}):
                assert notices.fetch_cargo_about() == store / f"{name}.tar.gz"
                assert (store / f"{name}.tar.gz").read_bytes() == payload
                # A hit is read, not downloaded again.
                assert notices.fetch_cargo_about() == store / f"{name}.tar.gz"
            assert notices.run.call_count == 1

    def test_every_pinned_file_is_kept_and_read_without_the_network(self):
        # Where cargo resolves each clarified crate from: the commit each
        # version was published from, read from the registry's sources.
        about = (ROOT / "about.toml").read_text()
        sources = notices.clarification_sources(about)
        # The repository's own kept files, with no command allowed to run:
        # every pin of the tables and about.toml reads its checked copy.
        kept = json.loads((notices.VENDORED / notices.VENDORED_INDEX).read_text())
        used = set()
        with mock.patch.object(notices, "run", side_effect=AssertionError("a command ran")), \
                mock.patch.object(notices, "download", side_effect=AssertionError("a download")):
            for url, digest in notices.table_pins():
                path = notices.pinned(url, digest)
                assert hashlib.sha256(path.read_bytes()).hexdigest() == digest, url
                used.add(path.name)
            clarifications = notices.git_clarifications(about)
            assert clarifications, "about.toml clarifies crates from their repositories"
            for crate, path, checksum in clarifications:
                assert sources[(crate, path)], crate
                for url in sources[(crate, path)]:
                    used.add(notices.pinned(url, checksum).name)
            offline = notices.offline_about(about, sources)
        # cargo about reads each `git` clarification from its kept copy.
        assert ".clarify.git]]" not in offline
        for crate, _, checksum in clarifications:
            path = re.search(
                rf'^\[\[{re.escape(crate)}\.clarify\.files\]\]\npath = "([^"]+)"\nchecksum = "{checksum}"$',
                offline,
                re.MULTILINE,
            ).group(1)
            assert hashlib.sha256(Path(path).read_bytes()).hexdigest() == checksum, crate
        assert tomllib.loads(offline)["accepted"] == ACCEPTED
        # Nothing kept that nothing pins, and nothing in the folder unindexed.
        assert set(kept) == used
        assert {path.name for path in notices.VENDORED.iterdir()} == used | {notices.VENDORED_INDEX}

    def test_a_git_clarification_must_be_a_path_and_a_checksum(self):
        checksum = "0" * 64
        good = f'[x.clarify]\nlicense = "MIT"\n[[x.clarify.git]]\npath = "LICENSE"\nchecksum = "{checksum}"\n'
        assert notices.git_clarifications(good) == [("x", "LICENSE", checksum)]
        # Anything else that may read a crate's repository fails, however
        # it is written, rather than reaching cargo about unrewritten.
        odd_ways = (
            good.replace('path = "LICENSE"', 'path = "LICENSE"\nlicense = "MIT"'),
            # A key after the checksum belongs to the same entry.
            good + 'license = "MIT"\n',
            good + '# a comment\n\nstart = 1\n',
            good.replace("[[x.clarify.git]]", "[[x.clarify.git ]]"),
            good.replace("[[x.clarify.git]]", '[[x.clarify."git"]]'),
            good.replace("[[x.clarify.git]]", "[[ x.clarify.git]]"),
            good.replace("[[x.clarify.git]]", '[[x.clarify."\\u0067it"]]'),
            f'[x.clarify]\nlicense = "MIT"\ngit = [{{ path = "LICENSE", checksum = "{checksum}" }}]\n',
            f'x.clarify.git = [{{ path = "LICENSE", checksum = "{checksum}" }}]\n',
            f'x = {{ clarify = {{ git = [{{ path = "LICENSE", checksum = "{checksum}" }}] }} }}\n',
            good + '[y.clarify]\nlicense = "MIT"\n"git" = []\n',
        )
        # The same on every Python version, with or without tomllib.
        for parser in (notices.parse_toml, lambda text: None):
            with mock.patch.object(notices, "parse_toml", side_effect=parser):
                assert notices.git_clarifications(good) == [("x", "LICENSE", checksum)]
                for odd in odd_ways:
                    with self.subTest(odd=odd, parser=parser), self.assertRaises(notices.Failure):
                        notices.git_clarifications(odd)

    def test_each_clarified_file_of_a_crate_reads_its_own_kept_copy(self):
        license, notice = "MIT License\n\nCopyright (c) 2017 Someone\n", "Some NOTICE\n"
        digest = lambda text: hashlib.sha256(text.encode()).hexdigest()
        about = (
            '[x.clarify]\nlicense = "MIT"\n'
            f'[[x.clarify.git]]\npath = "LICENSE"\nchecksum = "{digest(license)}"\n'
            f'[[x.clarify.git]]\npath = "NOTICE"\nchecksum = "{digest(notice)}"\n'
        )
        commit = "https://raw.githubusercontent.com/someone/x/" + "1" * 40
        sources = {("x", "LICENSE"): [f"{commit}/LICENSE"], ("x", "NOTICE"): [f"{commit}/NOTICE"]}
        with self.kept({f"{commit}/LICENSE": license, f"{commit}/NOTICE": notice}) as vendored:
            offline = notices.offline_about(about, sources)
        assert f'path = "{vendored}/kept-0"\nchecksum = "{digest(license)}"' in offline
        assert f'path = "{vendored}/kept-1"\nchecksum = "{digest(notice)}"' in offline

    def test_a_clarification_reads_only_the_file_kept_from_its_resolved_commit(self):
        license = "MIT License\n\nCopyright (c) 2017 Someone\n"
        checksum = hashlib.sha256(license.encode()).hexdigest()
        about = f'[x.clarify]\nlicense = "MIT"\n[[x.clarify.git]]\npath = "LICENSE"\nchecksum = "{checksum}"\n'
        kept_from = "https://raw.githubusercontent.com/someone/x/" + "1" * 40 + "/LICENSE"
        with self.kept({kept_from: license}) as vendored:
            offline = notices.offline_about(about, {("x", "LICENSE"): [kept_from]})
            assert f'[[x.clarify.files]]\npath = "{vendored}/kept-0"\nchecksum = "{checksum}"' in offline
            # Another version (another commit), or another repository, the
            # file was not checked from: it fails rather than reading the
            # old file, as cargo about would read the new commit's.
            for resolved in (
                ["https://raw.githubusercontent.com/someone/x/" + "2" * 40 + "/LICENSE"],
                [kept_from, "https://raw.githubusercontent.com/other/x/" + "1" * 40 + "/LICENSE"],
            ):
                with self.subTest(resolved=resolved), self.assertRaisesRegex(notices.Failure, "was not taken from|is not kept"):
                    notices.offline_about(about, {("x", "LICENSE"): resolved})

    def test_a_kept_path_with_any_unicode_or_git_in_it_is_valid_toml(self):
        checksum = "0" * 64
        about = f'[x.clarify]\nlicense = "MIT"\n[[x.clarify.git]]\npath = "LICENSE"\nchecksum = "{checksum}"\n'
        # A checkout anywhere: under ~/git, in a folder named like git, or
        # with any Unicode in its path.
        for odd in (
            self.root / 'River Pilot 🚢 "ship" \\ é',
            self.root / "git" / "river-pilot-git" / "scripts" / "notices-upstream",
        ):
            odd.mkdir(parents=True)
            (odd / "LICENSE").write_text("x")
            with self.subTest(odd=odd), mock.patch.object(notices, "pinned", return_value=odd / "LICENSE"):
                offline = notices.offline_about(about, {("x", "LICENSE"): ["https://example.invalid/LICENSE"]})
                files = tomllib.loads(offline)["x"]["clarify"]["files"]
                assert files == [{"path": str(odd / "LICENSE"), "checksum": checksum}]

    def test_cargo_about_runs_offline_after_cargo_fetch(self):
        crate = self.root / "crate"
        crate.mkdir()
        (crate / "Cargo.toml").write_text("")
        commands, configs = [], []

        def run(args, cwd=None):
            commands.append(args)
            if args[0].endswith("cargo-about"):
                configs.append(Path(args[args.index("--config") + 1]).read_text())
                Path(args[args.index("--output-file") + 1]).write_text(
                    f"@@ crate x 1.0.0 {crate / 'Cargo.toml'}\n@@ notices\nPART 1. RUST CRATES\n"
                )
            return ""

        with mock.patch.object(notices, "cargo_about", return_value=self.root / "cargo-about"), \
                mock.patch.object(notices, "clarification_sources", return_value=notices.clarification_sources(
                    (ROOT / "about.toml").read_text())), \
                mock.patch.object(notices, "run", side_effect=run):
            notices.rust_part(notices.DESKTOP_MANIFEST, [], self.cache)
        fetch, about = commands
        assert fetch == ["cargo", "fetch", "--locked", "--manifest-path", str(notices.DESKTOP_MANIFEST)]
        assert about[1:5] == ["generate", "--locked", "--offline", "--fail"]
        assert ".clarify.git]]" not in configs[0] and ".clarify.files]]" in configs[0]

    def test_cargo_about_is_read_from_where_ci_keeps_it(self):
        host = ("Linux", "x86_64")
        triple, _ = notices.CARGO_ABOUT_ARCHIVES[host]
        name = f"cargo-about-{notices.CARGO_ABOUT_VERSION}-{triple}"
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w:gz") as tar:
            binary = b"#!/bin/sh\necho cargo-about\n"
            info = tarfile.TarInfo(f"{name}/cargo-about")
            info.size = len(binary)
            tar.addfile(info, io.BytesIO(binary))
        payload = archive.getvalue()
        store, scratch = self.root / "ci-cache", self.root / "scratch"
        store.mkdir()
        scratch.mkdir()
        (store / f"{name}.tar.gz").write_bytes(payload)
        pinned = {host: (triple, hashlib.sha256(payload).hexdigest())}
        with mock.patch.object(notices.platform, "system", return_value=host[0]), \
                mock.patch.object(notices.platform, "machine", return_value=host[1]), \
                mock.patch.dict(notices.CARGO_ABOUT_ARCHIVES, pinned), \
                mock.patch.dict(os.environ, {"RIVER_PILOT_CARGO_ABOUT_CACHE": str(store)}), \
                mock.patch.object(notices, "run", side_effect=AssertionError("a download")):
            assert notices.cargo_about(self.cache, scratch).read_bytes() == binary
            # The key names the version, the build and its SHA-256, so a new
            # pin never reuses a cached archive.
            assert notices.cargo_about_key() == f"{name}-{pinned[host][1]}"
        assert not self.cache.exists()

    def test_the_desktop_app_must_link_the_daemon_and_the_installer(self):
        def metadata(*names, target=None):
            return {
                "packages": [
                    {
                        "manifest_path": str(notices.DESKTOP_MANIFEST),
                        "dependencies": [
                            {"name": name, "kind": None, "target": target, "uses_default_features": True}
                            for name in names
                        ],
                    }
                ]
            }

        notices.check_desktop_links(metadata("anyhow", "river-pilot-daemon", "river-pilot-installer"))
        with self.assertRaisesRegex(notices.Failure, "river-pilot-installer"):
            notices.check_desktop_links(metadata("river-pilot-daemon"))
        with self.assertRaisesRegex(notices.Failure, "river-pilot-daemon, river-pilot-installer"):
            notices.check_desktop_links(
                metadata("river-pilot-daemon", "river-pilot-installer", target="cfg(unix)")
            )

    def test_the_template_names_each_crate_before_the_text_that_ships(self):
        rendered = (
            "@@ crate anyhow 1.0.0 /registry/anyhow-1.0.0/Cargo.toml\n"
            "@@ crate odd 2.0.0 /a path/with spaces/Cargo.toml\n"
            "@@ standard Apache-2.0 anyhow 1.0.0\n"
            "@@ notices\nPART 1. RUST CRATES  \r\n\nMIT License\n"
        )
        for line in (
            "@@ crate anyhow 1.0.0",
            "anyhow 1.0.0 /registry/anyhow-1.0.0/Cargo.toml",
            "@@ standard MIT anyhow 1.0.0 extra",
            "@@ standard  anyhow 1.0.0",
        ):
            with self.assertRaisesRegex(notices.Failure, "unexpected line"):
                notices.split_rendered(f"{line}\n@@ notices\nPART 1.\n")
        text, crates, standard = notices.split_rendered(rendered)
        assert text == "PART 1. RUST CRATES\n\nMIT License"
        assert crates == [
            ("anyhow", "1.0.0", Path("/registry/anyhow-1.0.0")),
            ("odd", "2.0.0", Path("/a path/with spaces")),
        ]
        assert standard == [("Apache-2.0", "anyhow", "1.0.0")]
        with self.assertRaisesRegex(notices.Failure, "marker"):
            notices.split_rendered("PART 1. RUST CRATES\n")
        template = notices.TEMPLATE.read_text()
        assert "@@ crate {{{package.name}}} {{{package.version}}} {{{package.manifest_path}}}" in template
        assert "\n@@ notices\n" in template
        assert "@@ standard {{{../id}}} {{{crate.name}}} {{{crate.version}}}" in template

    def test_a_crate_must_not_lose_its_copyright_notice_to_a_standard_text(self):
        # Apache-2.0's standard text is the license whole; MIT's has a placeholder holder.
        notices.check_standard_texts([("Apache-2.0", "anyhow", "1.0.0"), ("MIT", "objc2", "0.6.5")])
        # An exception holds for the license and version it was read for alone.
        for changed in (("MIT", "objc2", "0.7.0"), ("BSD-3-Clause", "objc2", "0.6.5")):
            with self.assertRaisesRegex(notices.Failure, "objc2"):
                notices.check_standard_texts([changed])
        with self.assertRaisesRegex(notices.Failure, r"minisign-verify 0\.3\.0 \(MIT\), zstd-sys 2\.0\.0 \(BSD-3-Clause\)"):
            notices.check_standard_texts(
                [("BSD-3-Clause", "zstd-sys", "2.0.0"), ("MIT", "minisign-verify", "0.3.0")]
            )

    def test_about_clarifies_each_crate_with_its_files_checksums(self):
        about = tomllib.loads((ROOT / "about.toml").read_text())
        clarified = {name: config["clarify"] for name, config in about.items() if isinstance(config, dict) and "clarify" in config}
        assert {"minisign-verify", "aws-lc-sys", "alloc-stdlib", "dlopen2"} <= set(clarified)
        for name, clarify in clarified.items():
            files = clarify.get("files", []) + clarify.get("git", [])
            assert files, name
            for file in files:
                assert len(file["checksum"]) == 64 and int(file["checksum"], 16) >= 0, name

    def test_licenses_must_be_accepted(self):
        for expression in ("MIT", "(MPL-2.0 OR Apache-2.0)", "Apache-2.0 OR MIT", "MIT AND ISC"):
            assert notices.allowed(expression, ACCEPTED), expression
        for expression in ("GPL-3.0", "EPL-2.0", "MIT AND GPL-3.0", "(MIT OR (GPL-3.0 AND ISC))", ""):
            assert not notices.allowed(expression, ACCEPTED), expression

    def test_a_package_carries_its_license_and_notice_files(self):
        path = self.package(
            "es-toolkit",
            {
                "LICENSE": MIT + "\r\n",
                "NOTICE": "Parts derive from Lodash.\n",
                "license-update.mjs": "code",
                "LICENSE.spdx": "SPDXVersion: SPDX-2.1",
            },
            repository={"type": "git", "url": "git+https://github.com/toss/es-toolkit.git"},
        )
        package = notices.js_package(path, "MIT", ACCEPTED, self.cache)
        assert package == notices.Package(
            "es-toolkit",
            "1.0.0",
            "MIT",
            "https://github.com/toss/es-toolkit",
            MIT + "\n\nNOTICE:\n\nParts derive from Lodash.",
        )

    def test_several_license_files_are_each_named(self):
        path = self.package("dompurify", {"LICENSE": "Apache text", "LICENSE-MPL": "MPL text"})
        package = notices.js_package(path, "(MPL-2.0 OR Apache-2.0)", ACCEPTED, self.cache)
        assert package.text == "LICENSE:\n\nApache text\n\nLICENSE-MPL:\n\nMPL text"

    def test_a_package_without_a_license_file_gets_its_repositorys_checked_copy(self):
        path = self.package(
            "remark-math",
            {"LICENSE.spdx": "SPDXVersion: SPDX-2.1"},
            version="6.0.0",
            author="Someone Else",
        )
        url, digest = notices.UPSTREAM_LICENSES[("remark-math", "6.0.0")][0]
        upstream = "(The MIT License)\n\nCopyright (c) 2017 The Author\n"
        pinned = {("remark-math", "6.0.0"): [(url, hashlib.sha256(upstream.encode()).hexdigest())]}
        # A kept file that is not the pinned one, one changed since it was
        # kept, or one kept from another URL fails; nothing is downloaded.
        with self.kept({url: upstream}):
            with self.assertRaisesRegex(notices.Failure, "is not kept in"):
                notices.js_package(path, "MIT", ACCEPTED, self.cache)
        with self.kept({url: upstream}, tampered={url}), mock.patch.dict(notices.UPSTREAM_LICENSES, pinned):
            with self.assertRaisesRegex(notices.Failure, "not the pinned"):
                notices.js_package(path, "MIT", ACCEPTED, self.cache)
        with self.kept({"https://example.invalid/license": upstream}), mock.patch.dict(notices.UPSTREAM_LICENSES, pinned):
            with self.assertRaisesRegex(notices.Failure, "was not taken from"):
                notices.js_package(path, "MIT", ACCEPTED, self.cache)
        with self.kept({url: upstream}), mock.patch.dict(notices.UPSTREAM_LICENSES, pinned):
            package = notices.js_package(path, "MIT", ACCEPTED, self.cache)
        # The repository's own notice, never one made up from package.json.
        assert package.text == f"{url}:\n\n(The MIT License)\n\nCopyright (c) 2017 The Author"
        assert "Someone Else" not in package.text
        # Every Tauri plugin's pinned files are its repository's, at a commit.
        for (name, _), files in notices.UPSTREAM_LICENSES.items():
            for url, digest in files:
                assert url.startswith("https://raw.githubusercontent.com/"), name
                assert len(digest) == 64, name

    def test_a_package_without_any_license_file_fails(self):
        path = self.package("bare", {"LICENSE.spdx": "SPDXVersion: SPDX-2.1"}, author="A. Person")
        with self.assertRaisesRegex(notices.Failure, "carries no license file"):
            notices.js_package(path, "MIT", ACCEPTED, self.cache)

    def test_an_undeclared_license_needs_its_file_read(self):
        path = self.package("khroma", {"license": MIT}, version="2.1.0", repository="github:fabiospampinato/khroma")
        package = notices.js_package(path, "Unknown", ACCEPTED, self.cache)
        assert (package.license, package.source) == ("MIT", "https://github.com/fabiospampinato/khroma")
        path = self.package("khroma", {"license": "All rights reserved."}, version="2.2.0")
        with self.assertRaisesRegex(notices.Failure, "declares no license"):
            notices.js_package(path, "Unknown", ACCEPTED, self.cache)
        with mock.patch.dict(notices.UNDECLARED, {("khroma", "2.2.0"): ("MIT", "Permission is hereby granted")}):
            with self.assertRaisesRegex(notices.Failure, "no longer says"):
                notices.js_package(path, "Unknown", ACCEPTED, self.cache)

    def test_only_elkjs_may_be_epl_and_it_says_where_its_source_is(self):
        path = self.package("elkjs", {"LICENSE.md": "# Eclipse Public License - v 2.0"}, version="0.9.3")
        package = notices.js_package(path, "EPL-2.0", ACCEPTED, self.cache)
        assert "https://github.com/kieler/elkjs/tree/0.9.3" in package.text.replace("\n", " ")
        assert package.text.endswith("# Eclipse Public License - v 2.0")
        path = self.package("other", {"LICENSE": "Eclipse Public License"})
        with self.assertRaisesRegex(notices.Failure, "does not accept"):
            notices.js_package(path, "EPL-2.0", ACCEPTED, self.cache)

    def resolved(self, pins):
        return {"pins": pins, "version": 3}

    def pin(self, identity, version, revision, location=None):
        return {
            "identity": identity,
            "kind": "remoteSourceControl",
            "location": location or f"https://github.com/swiftlang/{identity}.git",
            "state": {"revision": revision, "version": version},
        }

    def test_the_iphone_apps_swift_packages_carry_their_checked_files(self):
        swift = self.root / "RiverPilotKit.resolved"
        xcode = self.root / "Xcode.resolved"
        known = notices.SWIFT_PACKAGES["swift-cmark"]
        pins = [self.pin("swift-cmark", known.version, known.revision)]
        for path in (swift, xcode):
            path.write_text(json.dumps(self.resolved(pins)))
        copying = "Copyright (c) 2014, John MacFarlane\n\n-----\n\nhoudini: MIT\n"
        data = "# CaseFolding-9.0.0.txt\n# (c) 2016 Unicode, Inc.\n0041; C; 0061\n"
        unicode = "UNICODE LICENSE V3\n"
        served = {
            f"https://raw.githubusercontent.com/swiftlang/swift-cmark/{known.revision}/COPYING": copying,
            f"https://raw.githubusercontent.com/swiftlang/swift-cmark/{known.revision}/data/CaseFolding.txt": data,
            notices.UNICODE_3_0: unicode,
        }
        digest = lambda text: hashlib.sha256(text.encode()).hexdigest()
        pinned = known._replace(
            files=[
                notices.SwiftFile("COPYING", digest(copying)),
                notices.SwiftFile("data/CaseFolding.txt", digest(data), note="its notice", head=2),
                notices.SwiftFile(notices.UNICODE_3_0, digest(unicode)),
            ]
        )
        with mock.patch.object(notices, "SWIFT_RESOLVED", swift), \
                mock.patch.object(notices, "XCODE_RESOLVED", xcode), \
                self.kept(served), \
                mock.patch.dict(notices.SWIFT_PACKAGES, {"swift-cmark": pinned}, clear=True):
            packages = notices.swift_packages(ACCEPTED, self.cache)
            assert packages == [
                notices.Package(
                    "swift-cmark", "0.9.0", "BSD-2-Clause AND MIT AND Unicode-3.0",
                    "https://github.com/swiftlang/swift-cmark",
                    "COPYING:\n\nCopyright (c) 2014, John MacFarlane\n\n-----\n\nhoudini: MIT"
                    "\n\ndata/CaseFolding.txt (its first 2 lines), its notice:\n\n"
                    "# CaseFolding-9.0.0.txt\n# (c) 2016 Unicode, Inc."
                    f"\n\n{notices.UNICODE_3_0}:\n\nUNICODE LICENSE V3",
                )
            ]
            # Another revision, an unknown or a dropped package, a pin of
            # another kind or twice, or pins Xcode does not share, fail until
            # someone reads the files again.
            other = self.pin("swift-collections", "1.0.0", "1" * 40)
            for changed, error in (
                ([self.pin("swift-cmark", "0.9.1", "0" * 40)], "SWIFT_PACKAGES"),
                ([*pins, other], "SWIFT_PACKAGES"),
                ([self.pin("swift-cmark", known.version, known.revision, "https://github.com/someone/swift-cmark.git")], "SWIFT_PACKAGES"),
                ([], "SWIFT_PACKAGES"),
                ([{**pins[0], "kind": "localSourceControl"}], "not from source control"),
                ([*pins, *pins], "twice"),
            ):
                swift.write_text(json.dumps(self.resolved(changed)))
                xcode.write_text(json.dumps(self.resolved(changed)))
                with self.assertRaisesRegex(notices.Failure, error):
                    notices.swift_packages(ACCEPTED, self.cache)
            swift.write_text(json.dumps(self.resolved(pins)))
            xcode.write_text(json.dumps(self.resolved([])))
            with self.assertRaisesRegex(notices.Failure, "pin different packages"):
                notices.swift_packages(ACCEPTED, self.cache)

    def test_the_swift_package_table_matches_the_apps_pins(self):
        pins = notices.resolved_pins(notices.SWIFT_RESOLVED)
        assert notices.resolved_pins(notices.XCODE_RESOLVED) == pins
        assert set(pins) == set(notices.SWIFT_PACKAGES)
        for identity, known in notices.SWIFT_PACKAGES.items():
            assert pins[identity]["state"]["revision"] == known.revision, identity
            assert notices.allowed(known.license, ACCEPTED), identity
            for file in known.files:
                assert len(file.sha256) == 64 and int(file.sha256, 16) >= 0, (identity, file.path)
        # swift-cmark carries its whole COPYING, and the Unicode notice and
        # license of the data its case folding is generated from, whatever
        # the Rust crates carry.
        cmark = notices.SWIFT_PACKAGES["swift-cmark"].files
        assert [(file.path, file.head) for file in cmark] == [
            ("COPYING", 0), ("data/CaseFolding.txt", 5), (notices.UNICODE_3_0, 0),
        ]
        assert "Unicode-3.0" in notices.SWIFT_PACKAGES["swift-cmark"].license

    def test_the_generated_binding_names_its_templates_and_their_source(self):
        mpl = ["Mozilla Public License Version 2.0\n..."]
        text = notices.generated_binding(mpl, "swift")
        version = notices.locked_version("uniffi_bindgen")
        assert f"uniffi_bindgen {version} (https://github.com/mozilla/uniffi-rs)" in text
        flat = " ".join(text.split())
        assert f"https://crates.io/crates/uniffi_bindgen/{version}" in flat
        assert f"https://github.com/mozilla/uniffi-rs/tree/v{version}/uniffi_bindgen/src/bindings/swift/templates" in flat
        assert "iPhone app" in flat and "Swift templates" in flat
        # The Android app's Kotlin binding names its own templates.
        kotlin = " ".join(notices.generated_binding(mpl, "kotlin").split())
        assert f"https://github.com/mozilla/uniffi-rs/tree/v{version}/uniffi_bindgen/src/bindings/kotlin/templates" in kotlin
        assert "Android app" in kotlin and "Kotlin templates" in kotlin and "swift" not in kotlin
        # It refers to the MPL text the uniffi crates bring; without it, it fails.
        with self.assertRaisesRegex(notices.Failure, "Mozilla Public License"):
            notices.generated_binding(["MIT License"], "kotlin")
        with self.assertRaisesRegex(notices.Failure, "not one"):
            notices.locked_version("no-such-crate")
        # The binding's generator must be the uniffi the sync library links.
        lock = self.root / "Cargo.lock"
        lock.write_text(
            '[[package]]\nname = "uniffi"\nversion = "0.32.2"\n\n'
            '[[package]]\nname = "uniffi_bindgen"\nversion = "0.32.3"\n'
        )
        with mock.patch.object(notices, "CARGO_LOCK", lock):
            with self.assertRaisesRegex(notices.Failure, "uniffi 0.32.2 but uniffi_bindgen 0.32.3"):
                notices.generated_binding(mpl, "swift")

    def pom(self, name, licenses=(), parent=None, url="", scm=""):
        """A POM, in the Maven namespace, with its licenses and parent."""
        path = self.root / f"{name}.pom"
        parts = ['<project xmlns="http://maven.apache.org/POM/4.0.0">']
        if parent:
            parts.append(f"<parent><groupId>g</groupId><artifactId>{parent}</artifactId><version>1</version></parent>")
        if url:
            parts.append(f"<url>{url}</url>")
        if scm:
            parts.append(f"<scm><url>{scm}</url></scm>")
        if licenses:
            parts.append("<licenses>")
            parts.extend(f"<license><name>{n}</name><url>{u}</url></license>" for n, u in licenses)
            parts.append("</licenses>")
        parts.append("</project>")
        path.write_text("".join(parts))
        return str(path)

    def jar(self, name, files):
        path = self.root / f"{name}.jar"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("a/B.class", b"\xca\xfe")
            for entry, text in files.items():
                archive.writestr(entry, text)
        return str(path)

    def library(self, module, poms, archives, group="g", version="1.0"):
        return {"group": group, "module": module, "version": version, "archives": archives, "poms": poms}

    def listing(self, libraries):
        """The Gradle task's listing of `libraries`: each POM chain by coordinate."""
        poms = {}
        for library in libraries:
            coordinate = f"{library['group']}:{library['module']}:{library['version']}"
            chain = library.pop("poms")
            poms[coordinate] = chain[0]
            for path in chain[1:]:
                parent = notices.pom_parent(chain[chain.index(path) - 1])
                poms[parent] = path
        return {"libraries": libraries, "poms": poms}

    def test_a_pom_chain_follows_parents_without_a_count_and_ends_on_a_cycle(self):
        # Twenty parents deep: no depth cap.
        poms = {}
        for depth in range(20):
            parent = f"g:p{depth + 1}:1" if depth < 19 else None
            poms[f"g:p{depth}:1"] = self.pom(
                f"p{depth}", [("MIT License", "")] if depth == 19 else (), parent=parent and f"p{depth + 1}"
            )
        assert len(notices.pom_chain("g:p0:1", poms)) == 20
        assert notices.pom_licenses(notices.pom_chain("g:p0:1", poms)) == [("MIT License", "")]
        # a -> b -> a: each POM once, then it ends.
        cycle = {"g:a:1": self.pom("a", parent="b"), "g:b:1": self.pom("b", parent="a")}
        assert notices.pom_chain("g:a:1", cycle) == [cycle["g:a:1"], cycle["g:b:1"]]
        # A cycle that never names a license still fails closed.
        listing = {"libraries": [self.library("a", None, [self.jar("a", {})], version="1")], "poms": cycle}
        del listing["libraries"][0]["poms"]
        walked = []
        real = notices.pom_chain

        def walk(coordinate, poms):
            walked.append(real(coordinate, poms))
            return walked[-1]

        with mock.patch.object(notices, "pom_chain", side_effect=walk):
            with self.assertRaisesRegex(notices.Failure, "names no license"):
                notices.maven_packages(listing, ACCEPTED, self.cache)
        # The library's own POM was found, and its whole cycle walked once.
        assert walked == [[cycle["g:a:1"], cycle["g:b:1"]]]
        # A parent the build could not resolve ends the chain.
        assert notices.pom_chain("g:c:1", {"g:c:1": self.pom("c", parent="missing")}) == [str(self.root / "c.pom")]

    def test_android_libraries_take_their_license_from_the_nearest_pom_that_names_one(self):
        apache = "Apache License\nVersion 2.0, January 2004\n"
        url, _ = notices.SPDX_TEXTS["Apache-2.0"]
        pinned = {"Apache-2.0": (url, hashlib.sha256(apache.encode()).hexdigest())}
        parent = self.pom("parent", [("The Apache Software License, Version 2.0", "http://www.apache.org/licenses/LICENSE-2.0.txt")],
                          scm="https://github.com/example/lib")
        child = self.pom("child", parent="parent")
        bsd = self.pom("bsd", [("BSD-2-Clause", "https://opensource.org/licenses/BSD-2-Clause")])
        listing = [
            self.library("lib", [child, parent], [self.jar("lib", {"META-INF/NOTICE.txt": "Lib\nCopyright 2020 Example"})]),
            self.library("plain", [parent], [self.jar("plain", {})]),
            self.library("bsd", [bsd], [self.jar("bsd", {"META-INF/LICENSE.txt": "Copyright (c) 2015, Someone\n\nBSD terms"})]),
        ]
        with self.kept({url: apache}), mock.patch.dict(notices.SPDX_TEXTS, pinned):
            packages = notices.maven_packages(self.listing(listing), ACCEPTED, self.cache)
        assert [(p.name, p.license, p.source) for p in packages] == [
            ("g:bsd", "BSD-2-Clause", ""),
            ("g:lib", "Apache-2.0", "https://github.com/example/lib"),
            ("g:plain", "Apache-2.0", "https://github.com/example/lib"),
        ]
        # The jar's own license file; the Apache text where it carries none,
        # with its NOTICE after it.
        assert packages[0].text == "Copyright (c) 2015, Someone\n\nBSD terms"
        assert packages[1].text == "Apache License\nVersion 2.0, January 2004\n\nMETA-INF/NOTICE.txt:\n\nLib\nCopyright 2020 Example"
        assert packages[2].text == "Apache License\nVersion 2.0, January 2004"

    def test_android_libraries_fail_closed(self):
        proprietary = self.pom("sdk", [("Android Software Development Kit License", "https://developer.android.com/studio/terms.html")])
        gpl = self.pom("gpl", [("GPL-3.0", "https://www.gnu.org/licenses/gpl-3.0.txt")])
        mit = self.pom("mit", [("MIT License", "http://www.opensource.org/licenses/mit-license.php")])
        two = self.pom("two", [("MIT License", ""), ("The Apache License, Version 2.0", "")])
        bare = self.pom("bare")
        for library, error in (
            (self.library("sdk", [proprietary], [self.jar("sdk", {})]), "does not know"),
            (self.library("bare", [bare], [self.jar("bare", {})]), "names no license"),
            # Several licenses may be a choice or all apply; a person decides.
            (self.library("two", [two], [self.jar("two", {})]), "names 2 licenses"),
            # A license that names a holder needs the library's own file.
            (self.library("mit", [mit], [self.jar("mit", {})]), "carries no license file"),
        ):
            with self.assertRaisesRegex(notices.Failure, error):
                notices.maven_package(library, ACCEPTED, self.cache)
        with mock.patch.dict(notices.POM_LICENSES, {"GPL-3.0": ({"gpl-3.0"}, set())}):
            with self.assertRaisesRegex(notices.Failure, "does not accept"):
                notices.maven_package(self.library("gpl", [gpl], [self.jar("gpl", {})]), ACCEPTED, self.cache)
        with self.assertRaisesRegex(notices.Failure, "lists no libraries"):
            notices.maven_packages({"libraries": [], "poms": {}}, ACCEPTED, self.cache)

    def test_a_library_offering_a_choice_is_taken_under_the_license_read_for_it(self):
        # JNA's POM names both licenses of its choice; River Pilot takes the Apache License 2.0.
        dual = self.pom("jna", [
            ("LGPL-2.1-or-later", "https://www.gnu.org/licenses/old-licenses/lgpl-2.1"),
            ("Apache-2.0", "https://www.apache.org/licenses/LICENSE-2.0.txt"),
        ])
        files = {
            "META-INF/LICENSE": "SPDX-License-Identifier: Apache-2.0 OR LGPL-2.1-or-later\nJava Native Access project (JNA) is dual-licensed",
            "META-INF/AL2.0": "Apache License\nVersion 2.0, January 2004",
        }
        library = self.library("jna", [dual], [self.jar("jna", files)], group="net.java.dev.jna", version="5.19.1")
        apache = "Apache License\nVersion 2.0, January 2004\nTERMS AND CONDITIONS\n"
        url, _ = notices.SPDX_TEXTS["Apache-2.0"]
        pinned = {"Apache-2.0": (url, hashlib.sha256(apache.encode()).hexdigest())}
        with self.kept({url: apache}), mock.patch.dict(notices.SPDX_TEXTS, pinned):
            package = notices.maven_package(dict(library), ACCEPTED, self.cache)
        assert package.license == "Apache-2.0"
        # Its own LICENSE says it offers a choice; the note says which, and the text of that license follows.
        assert package.text.startswith("SPDX-License-Identifier: Apache-2.0 OR LGPL-2.1-or-later")
        flat = " ".join(package.text.split())
        assert "net.java.dev.jna:jna is offered under a choice of licenses (LGPL-2.1-or-later, Apache-2.0); River Pilot distributes it under Apache-2.0:" in flat
        assert package.text.endswith("Apache License\nVersion 2.0, January 2004\nTERMS AND CONDITIONS")
        # Another version is read again before it ships.
        newer = self.library("jna", [dual], [self.jar("jna2", files)], group="net.java.dev.jna", version="5.20.0")
        with self.assertRaisesRegex(notices.Failure, "MAVEN_CHOICES .* holds net.java.dev.jna:jna 5.19.1, and the release build packages 5.20.0"):
            notices.maven_package(newer, ACCEPTED, self.cache)
        # A POM that no longer offers the license chosen, or offers no choice, fails closed.
        for names in ([("LGPL-2.1-or-later", ""), ("GPL-3.0", "")], [("Apache-2.0", "")]):
            pom = self.pom("changed", names)
            changed = self.library("jna", [pom], [self.jar("jna3", files)], group="net.java.dev.jna", version="5.19.1")
            with self.assertRaisesRegex(notices.Failure, "MAVEN_CHOICES .* takes net.java.dev.jna:jna:5.19.1 under Apache-2.0"):
                notices.maven_package(changed, ACCEPTED, self.cache)

    def test_the_android_file_opens_with_its_rust_library_when_it_packages_one(self):
        listing = self.root / "libraries.json"
        listing.write_text("{}")
        java = [notices.Package("g:lib", "1.0", "MIT", "", MIT)]
        rust = ["PART 1. RUST CRATES", "Mozilla Public License Version 2.0\n..."]
        metadata = json.dumps({"target_directory": str(self.root / "target")})
        with mock.patch.object(notices, "maven_packages", return_value=java), \
                mock.patch.object(notices, "rust_part", return_value=(list(rust), 7)) as part, \
                mock.patch.object(notices, "run", return_value=metadata):
            text, summary = notices.notices("android", listing, notices.SYNC_FFI_MANIFEST)
            assert part.call_args.args[1] == notices.ANDROID_TARGETS
            plain, plain_summary = notices.notices("android", listing)
        assert summary == "7 Rust crates, 1 Java and Kotlin libraries"
        flat = " ".join(text.split())
        assert flat.index("PART 1. RUST CRATES") < flat.index("Kotlin templates") < flat.index("PART 2. JAVA AND KOTLIN LIBRARIES") < flat.index("Used by: g:lib 1.0")
        assert "Part 1. Rust crates: those the River Pilot Android app's native library links" in text
        # Without one, as today: the libraries alone, as Part 1.
        assert plain_summary == "1 Java and Kotlin libraries"
        assert "PART 1. JAVA AND KOTLIN LIBRARIES" in plain and "RUST CRATES" not in plain and "Rust crates:" not in plain
        assert notices.ANDROID_TARGETS == ["aarch64-linux-android", "armv7-linux-androideabi", "x86_64-linux-android"]

    def test_cargo_about_is_given_each_target_on_its_own(self):
        class Generated(Exception):
            pass

        commands = []

        def run(command, **_):
            commands.append(command)
            if command[1] == "generate":
                raise Generated()
            return ""

        with mock.patch.object(notices, "cargo_about", return_value=Path("/cargo-about")), \
                mock.patch.object(notices, "clarification_sources", return_value={}), \
                mock.patch.object(notices, "run", side_effect=run):
            with self.assertRaises(Generated):
                notices.rust_part(notices.SYNC_FFI_MANIFEST, notices.ANDROID_TARGETS, self.cache)
            with self.assertRaises(Generated):
                notices.rust_part(notices.SYNC_FFI_MANIFEST, [], self.cache)
        generate = commands[1]
        given = [generate[i + 1] for i, argument in enumerate(generate) if argument == "--target"]
        assert given == notices.ANDROID_TARGETS
        # No target: about.toml's.
        assert "--target" not in commands[3]

    def test_a_reviewed_library_at_another_version_fails(self):
        apache = self.pom("apache", [("The Apache Software License, Version 2.0", "")])
        mit = self.pom("mit", [("MIT License", "")])
        for library, table in (
            # Its supplement (okhttp's Public Suffix List data) was read for 4.12.0 alone.
            (self.library("okhttp", [apache], [self.jar("okhttp", {})], group="com.squareup.okhttp3", version="4.12.1"),
             "MAVEN_SUPPLEMENTS"),
            (self.library("kotlin-stdlib", [apache], [self.jar("stdlib", {})], group="org.jetbrains.kotlin", version="2.3.0"),
             "MAVEN_SUPPLEMENTS"),
            (self.library("autolink", [mit], [self.jar("autolink", {})], group="org.nibor.autolink", version="0.12.0"),
             "MAVEN_UPSTREAM"),
        ):
            with self.assertRaisesRegex(notices.Failure, f"{table} .* holds .*, and the release build packages"):
                notices.maven_package(library, ACCEPTED, self.cache)

    def test_android_libraries_without_files_get_their_repositorys_and_supplements(self):
        mit = self.pom("autolink", [("MIT License", "http://www.opensource.org/licenses/mit-license.php")])
        license = "The MIT License (MIT)\n\nCopyright (c) 2015 Robin Stocker\n"
        upstream = {("org.nibor.autolink", "autolink"): ("0.11.0", [("https://example.invalid/LICENSE", hashlib.sha256(license.encode()).hexdigest())])}
        library = self.library("autolink", [mit], [self.jar("autolink", {})], group="org.nibor.autolink", version="0.11.0")
        with self.kept({"https://example.invalid/LICENSE": license}), mock.patch.dict(notices.MAVEN_UPSTREAM, upstream):
            package = notices.maven_package(library, ACCEPTED, self.cache)
        assert package.text == "The MIT License (MIT)\n\nCopyright (c) 2015 Robin Stocker"

        apache = self.pom("okhttp", [("The Apache Software License, Version 2.0", "https://www.apache.org/licenses/LICENSE-2.0.txt")])
        okhttp = self.library(
            "okhttp", [apache],
            [self.jar("okhttp", {"okhttp3/internal/publicsuffix/NOTICE": "Note that publicsuffixes.gz is compiled from The Public Suffix List"})],
            group="com.squareup.okhttp3", version="4.12.0",
        )
        texts = {"Apache-2.0": "Apache License\n", "MPL-2.0": "Mozilla Public License Version 2.0\n"}
        pinned = {
            license: (f"https://example.invalid/{license}", hashlib.sha256(text.encode()).hexdigest())
            for license, text in texts.items()
        }
        with self.kept({url: texts[license] for license, (url, _) in pinned.items()}), \
                mock.patch.dict(notices.SPDX_TEXTS, pinned):
            package = notices.maven_package(okhttp, ACCEPTED, self.cache)
        assert package.license == "Apache-2.0 AND MPL-2.0"
        assert package.text.startswith("Apache License\n\nokhttp3/internal/publicsuffix/NOTICE:\n\nNote that publicsuffixes.gz")
        flat = " ".join(package.text.split())
        assert "okhttp/src/test/resources/okhttp3/internal/publicsuffix/public_suffix_list.dat" in flat.replace(" ", "")
        assert package.text.endswith("Mozilla Public License Version 2.0")

    def test_kotlin_stdlib_carries_threeten_backports_own_notice(self):
        version, supplement = notices.MAVEN_SUPPLEMENTS[("org.jetbrains.kotlin", "kotlin-stdlib")]
        assert version == "2.2.20" and supplement.licenses == ["BSD-3-Clause"]
        assert "Stephen Colebourne & Michael Nascimento Santos" in supplement.note
        assert supplement.files == [(
            "https://raw.githubusercontent.com/JetBrains/kotlin/693c44ee79f62895a9b92bdd60fdd7a9bc29a975"
            "/license/third_party/threetenbp_license.txt",
            "d1bc53b493a3ab387b42717ed5c4b1976a5048996f81154278100bff86d39331",
        )]
        threeten = "Copyright (c) 2007-present, Stephen Colebourne & Michael Nascimento Santos.\n\nAll rights reserved.\n"
        apache = self.pom("stdlib", [("The Apache License, Version 2.0", "https://www.apache.org/licenses/LICENSE-2.0.txt")])
        url, _ = supplement.files[0]
        pinned_supplement = {("org.jetbrains.kotlin", "kotlin-stdlib"): (
            "2.2.20", supplement._replace(files=[(url, hashlib.sha256(threeten.encode()).hexdigest())]))}
        apache_text = "Apache License\n"
        spdx = {"Apache-2.0": ("https://example.invalid/apache", hashlib.sha256(apache_text.encode()).hexdigest())}
        library = self.library("kotlin-stdlib", [apache], [self.jar("stdlib", {})], group="org.jetbrains.kotlin", version="2.2.20")
        with self.kept({url: threeten, "https://example.invalid/apache": apache_text}), \
                mock.patch.dict(notices.MAVEN_SUPPLEMENTS, pinned_supplement), mock.patch.dict(notices.SPDX_TEXTS, spdx):
            package = notices.maven_package(library, ACCEPTED, self.cache)
        assert package.license == "Apache-2.0 AND BSD-3-Clause"
        assert package.text.endswith("Copyright (c) 2007-present, Stephen Colebourne & Michael Nascimento Santos.\n\nAll rights reserved.")

    def test_the_maven_tables_pin_every_file(self):
        assert set(notices.MAVEN_UPSTREAM) == {("org.nibor.autolink", "autolink")}
        assert set(notices.MAVEN_SUPPLEMENTS) == {
            ("com.squareup.okhttp3", "okhttp"),
            ("org.jetbrains.kotlin", "kotlin-stdlib"),
            ("org.jetbrains.kotlinx", "kotlinx-coroutines-core-jvm"),
            ("org.jetbrains.kotlinx", "kotlinx-coroutines-android"),
            ("org.jetbrains.kotlinx", "kotlinx-serialization-core-jvm"),
            ("org.jetbrains.kotlinx", "kotlinx-serialization-json-jvm"),
        }
        # Each choice was read from the library's own LICENSE, and is a license deny.toml allows.
        assert notices.MAVEN_CHOICES == {("net.java.dev.jna", "jna"): ("5.19.1", "Apache-2.0")}
        for key, (_, files) in notices.MAVEN_UPSTREAM.items():
            for url, digest in files:
                assert url.startswith("https://raw.githubusercontent.com/") and len(digest) == 64, key
        for key, (_, supplement) in notices.MAVEN_SUPPLEMENTS.items():
            for license in supplement.licenses:
                assert license in ACCEPTED, key
            for source, digest in supplement.files:
                assert source in notices.SPDX_TEXTS or (
                    re.match(r"https://raw\.githubusercontent\.com/[^/]+/[^/]+/[0-9a-f]{40}/", source) and len(digest) == 64
                ), (key, source)
        for license, (url, digest) in notices.SPDX_TEXTS.items():
            assert url.startswith("https://raw.githubusercontent.com/spdx/license-list-data/d46e94e"), license
            assert len(digest) == 64, license

    def test_an_aar_and_its_jars_are_searched_and_each_text_kept_once(self):
        aar = self.root / "lib.aar"
        with zipfile.ZipFile(aar, "w") as archive:
            archive.writestr("META-INF/androidx/lib/LICENSE.txt", "Apache License\n")
            archive.writestr("META-INF/NOTICE", "Outer notice\n")
            archive.writestr("classes.jar", b"PK")
        jar = self.jar("classes", {"META-INF/androidx/lib/LICENSE.txt": "Apache License\n", "META-INF/LICENSE-other.txt": "Other\n"})
        licenses, notice_files = notices.archive_texts([str(aar), jar])
        assert licenses == [("META-INF/androidx/lib/LICENSE.txt", "Apache License"), ("META-INF/LICENSE-other.txt", "Other")]
        assert notice_files == [("META-INF/NOTICE", "Outer notice")]

    def test_poms_name_licenses_by_name_or_address(self):
        assert notices.spdx_of("The Apache License, Version 2.0", "") == "Apache-2.0"
        assert notices.spdx_of("Apache 2.0", "http://www.apache.org/licenses/LICENSE-2.0.txt") == "Apache-2.0"
        assert notices.spdx_of("whatever", "https://www.apache.org/licenses/LICENSE-2.0.txt") == "Apache-2.0"
        assert notices.spdx_of("BSD-3-Clause", "") == "BSD-3-Clause"
        assert notices.spdx_of("MIT License", "") == "MIT"
        assert notices.spdx_of("Android Software Development Kit License", "https://developer.android.com/studio/terms.html") == ""
        # A name and an address that disagree are not settled by whichever matches first.
        with self.assertRaisesRegex(notices.Failure, "MIT, at .*, which is Apache-2.0"):
            notices.spdx_of("MIT License", "https://www.apache.org/licenses/LICENSE-2.0.txt")

    def test_raw_urls_name_a_github_file_at_a_revision(self):
        assert (
            notices.raw_url("https://github.com/swiftlang/swift-markdown.git", "abc", "NOTICE.txt")
            == "https://raw.githubusercontent.com/swiftlang/swift-markdown/abc/NOTICE.txt"
        )
        with self.assertRaisesRegex(notices.Failure, "not a GitHub repository"):
            notices.raw_url("https://example.com/x.git", "abc", "COPYING")

    def test_each_apps_header_says_what_it_covers(self):
        assert set(notices.APPS) == {"desktop", "ios", "android"}
        assert "Java and Kotlin" in notices.header("android")
        assert "river-pilot-daemon" in notices.header("desktop")
        assert "Swift packages" in notices.header("ios")
        assert "JavaScript" not in notices.header("ios")
        template = notices.TEMPLATE.read_text()
        # Crates under the MPL say where their source is.
        assert '{{#if (eq id "MPL-2.0")}}' in template
        assert "https://crates.io/crates/{{{crate.name}}}/{{{crate.version}}}" in template

    def test_packages_sharing_a_text_share_an_entry(self):
        packages = [
            notices.Package("d3-array", "3.0.0", "ISC", "https://github.com/d3/d3-array", "ISC text"),
            notices.Package("d3-axis", "3.0.0", "ISC", "", "ISC text"),
            notices.Package("zod", "1.0.0", "MIT", "https://github.com/colinhacks/zod", MIT),
        ]
        assert notices.js_entries(packages) == [
            f"{notices.RULE}\nISC\n\nUsed by:\n"
            "  d3-array 3.0.0 (https://github.com/d3/d3-array)\n  d3-axis 3.0.0\n\nISC text",
            f"{notices.RULE}\nMIT\n\nUsed by:\n  zod 1.0.0 (https://github.com/colinhacks/zod)\n\n{MIT}",
        ]


if __name__ == "__main__":
    unittest.main()
