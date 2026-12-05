#!/usr/bin/env python3
"""The spawn ban in clippy.toml holds: clippy refuses a raw spawn, and a raw
process-group signal, in every form an alias or re-export could take, an
exception that no longer spawns fails too, and test code is exempt.

A throwaway crate named `river-pilot-harness` (so the config's
`river_pilot_harness::environment::command` resolves in it as in the workspace) is
linted with this repository's clippy.toml and pinned toolchain. Each line
marked `// raw` must be refused (`clippy::disallowed_methods`), each marked
`// stale` must fail as an unfulfilled expectation, and nothing else may be
reported. Tokio comes from Cargo's cache (`--offline`), so run it after a
workspace build or `cargo fetch`.

Every exception's reason starts with why its spawn stays raw, one of
`CATEGORIES`, and never names git or gh.

Crates with a clippy.toml of their own (clippy reads only the nearest) must
carry every spawn and group-signal entry of the root one; that is checked
here too.

river-pilot-core uses the same lint for its reset rule: the modules that change the
disk outside the reset paths take an exception for `clippy::disallowed_methods`
(`CORE_REMOVALS`, a list that may only shrink), which lets a spawn through
there too. So core's clippy.toml also refuses the spawn types with
`clippy::disallowed_types`, proven here with a second throwaway crate linted
with core's configuration (`CORE_LIB`), and those modules may not name a
spawn or a signal that names no type (`UNTYPED`).
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# The river-pilot-core modules that change the disk outside the reset paths, and
# `reset_fs`, the reset's own, each with an exception for
# `clippy::disallowed_methods` of its own (`crates/core/clippy.toml`). Only
# these may take one, an `expect` with a reason that names no other lint, and
# the list may only shrink: a module that no longer changes the disk fails its
# `expect`. (`chatgpt.rs` is built only when `RIVER_PILOT_PROVIDER_SIGNIN` names the
# ChatGPT sign-in, and `api_keys.rs` takes its exception off macOS only.)
CORE_REMOVALS = {
    "crates/core/src/" + name
    for name in (
        "action.rs",
        "agent.rs",
        "api_keys.rs",
        "chatgpt.rs",
        "compose.rs",
        "config.rs",
        "daily.rs",
        "files.rs",
        "handoff.rs",
        "keybindings.rs",
        "machine.rs",
        "memory.rs",
        "memory_agent.rs",
        "migrate.rs",
        "oauth.rs",
        "peer_rows.rs",
        "phone_identity.rs",
        "private_file.rs",
        "purge.rs",
        "records.rs",
        "reset_fs.rs",
        "session.rs",
        "simulator/tool.rs",
        "snapshot.rs",
        "store.rs",
        "workflow.rs",
        "worktree_cleanup.rs",
    )
}
# A module-wide exception for `clippy::disallowed_methods`, also one taken
# only where a `cfg` holds (a module that changes the disk on one system), but
# not the crate root's exemption of test code (`cfg_attr(test, ...)`). Matched
# with whitespace removed.
MODULE_WIDE = re.compile(r"#!\[(cfg_attr\((?!test,).*?,)?(allow|expect)\(clippy::disallowed_methods\b")
# A spawn or a signal that names none of the refused types: in a module of
# CORE_REMOVALS, where `clippy::disallowed_methods` is let through, only this
# test refuses them.
# Matched against the whole file, comments too: a comment that trips it only
# costs a rewording, and stripping them could hide code after a `//` in a
# string.
UNTYPED = re.compile(
    r"environment::command\b|environment::\{[^}]*\b(command\b|self\s+as\b)|environment::\*|environment\s+as\b"
    r"|\blibc\s+as\b|\bkillpg\b|\blibc::kill\b|\bsignal::kill\b|\bkill(pg)?\s+as\b"
    r"|(?<![.\w])(?<!fn )kill(pg)?\s*\(|\bkill_process(_group)?\b|test_kill_process(_group)?\b"
)
# A type alias of a spawn type: one in another crate would get a `Command`
# past both lints in a module that lets removals through.
ALIAS = re.compile(r"\btype\s+\w+(<[^>]*>)?\s*=\s*[\w:]*\bCommand\b")
# A module-wide exception as `CORE_REMOVALS` take it, whitespace removed:
# `expect(clippy::disallowed_methods, reason = "...")`, alone or under a
# `cfg_attr` that is not the test exemption, and nothing else.
MODULE_WIDE_FORM = re.compile(
    r'#!\[(cfg_attr\((?!test,)(?:[^(),]|\([^()]*\))+,)?'
    r'expect\(clippy::disallowed_methods,reason="(?:[^"\\]|\\.)+"\)(?(1)\))\]'
)
LIB = r"""#![cfg_attr(test, allow(clippy::disallowed_methods, reason = "tests start programs directly"))]
#![allow(dead_code, unused_imports)]

pub mod environment {
    pub fn command(program: &str) -> tokio::process::Command {
        #[expect(clippy::disallowed_methods, reason = "the factory itself")]
        tokio::process::Command::new(program)
    }

    fn same_module() {
        let _ = command("x"); // raw
    }
}

mod full {
    fn f() {
        let _ = std::process::Command::new("git"); // raw
        let _ = tokio::process::Command::new("gh"); // raw
    }
}

mod bare {
    use std::process::Command;
    fn f() {
        let _ = Command::new("git"); // raw
    }
}

mod nested_import {
    use std::{io, process::{Command, Stdio}};
    fn f() {
        let _ = Command::new("git"); // raw
    }
}

mod use_as {
    use tokio::process::Command as Tokio;
    fn f() {
        let _ = Tokio::new("gh"); // raw
    }
}

mod type_alias {
    type Process = std::process::Command;
    fn f() {
        let _ = Process::new("git"); // raw
    }
}

mod module_alias {
    use std::process as child;
    fn f() {
        let _ = child::Command::new("git"); // raw
    }
}

mod reexport {
    pub use std::process::Command as Reexported;
}

mod through_reexport {
    fn f() {
        let _ = crate::reexport::Reexported::new("git"); // raw
    }
}

mod function_pointer {
    fn f() {
        let new = std::process::Command::new; // raw
        let _ = new("git");
    }
}

mod harness_imported {
    use crate::environment::command;
    fn f() {
        let _ = command("gh"); // raw
    }
}

mod harness_alias {
    use crate::environment::command as start;
    fn f() {
        let _ = start("gh"); // raw
    }
}

mod harness_module_alias {
    use crate::environment as env;
    fn f() {
        let _ = env::command("gh"); // raw
    }
}

mod macro_built {
    macro_rules! spawn {
        ($program:expr) => {
            std::process::Command::new($program) // raw
        };
    }
    fn f() {
        let _ = spawn!("git");
    }
}

mod exception {
    #[expect(clippy::disallowed_methods, reason = "a listed exception")]
    fn f() {
        let _ = std::process::Command::new("ls");
    }

    #[expect(clippy::disallowed_methods, reason = "its spawn has gone")] // stale
    fn g() {}
}

mod grouped_is_fine {
    struct Grouped;
    impl Grouped {
        fn new(_: &str) -> Self {
            Grouped
        }
    }
    struct Command;
    impl Command {
        fn new(_: &str) -> Self {
            Command
        }
    }
    fn f() {
        let _ = Grouped::new("git");
        let _ = Command::new("git");
    }
}

mod group_signals {
    use libc::killpg as signal_group;
    fn f() {
        let _ = unsafe { libc::killpg(1, 0) }; // raw
        let _ = unsafe { nix::libc::killpg(1, 0) }; // raw
        let _ = unsafe { signal_group(1, 0) }; // raw
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(1), None); // raw
        let group = rustix::process::Pid::from_raw(1).unwrap();
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::TERM); // raw
        let _ = rustix::process::test_kill_process_group(group); // raw
        let _ = unsafe { libc::kill(-1, 0) }; // raw
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(-1), None); // raw
        let _ = rustix::process::kill_process(group, rustix::process::Signal::TERM); // raw
        let _ = rustix::process::test_kill_process(group);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_starts_programs_directly() {
        let _ = std::process::Command::new("git");
        let _ = tokio::process::Command::new("gh");
    }
}
"""

# Linted with river-pilot-core's clippy.toml. Each line marked `// type` must be
# refused as a spawn type (`clippy::disallowed_types`), `// raw` as a method,
# `// both` as both, `// stale` as an unfulfilled expectation.
CORE_LIB = r"""#![cfg_attr(test, allow(clippy::disallowed_methods, clippy::disallowed_types, reason = "tests"))]
#![allow(dead_code, unused_imports)]

pub mod environment {
    #[expect(clippy::disallowed_methods, clippy::disallowed_types, reason = "the factory itself")]
    pub fn command(program: &str) -> tokio::process::Command {
        tokio::process::Command::new(program)
    }
}

mod reset {
    fn f() {
        let _ = std::fs::remove_file("x"); // raw
        let _ = std::process::Command::new("ls"); // both
    }
}

mod removes {
    #![expect(clippy::disallowed_methods, reason = "it changes the disk outside the reset paths")]
    fn f() {
        let _ = std::fs::remove_file("x");
        let _ = std::process::Command::new("ls"); // type
        let _ = tokio::process::Command::new("ls"); // type
        let new = std::process::Command::new; // type
        let _ = new("ls");
    }
    fn g(_: &mut std::process::Command) {} // type
}

mod removes_imported {
    #![expect(clippy::disallowed_methods, reason = "it changes the disk outside the reset paths")]
    use std::process::Command; // type
    fn f() {
        let _ = std::fs::remove_file("x");
        let _ = Command::new("ls"); // type
    }
}

mod removes_aliased {
    #![expect(clippy::disallowed_methods, reason = "it changes the disk outside the reset paths")]
    use tokio::process as child;
    type Process = std::process::Command; // type
    fn f() {
        let _ = std::fs::remove_file("x");
        let _ = Process::new("ls");
        let _ = child::Command::new("ls"); // type
    }
}

mod exception {
    #![expect(clippy::disallowed_methods, reason = "it changes the disk outside the reset paths")]
    fn f() {
        let _ = std::fs::remove_file("x");
        #[expect(clippy::disallowed_methods, clippy::disallowed_types, reason = "run to completion: ls")]
        let _ = std::process::Command::new("ls");
    }

    #[expect(clippy::disallowed_types, reason = "its spawn has gone")] // stale
    fn g() {}
}

mod no_longer_removes {
    #![expect(clippy::disallowed_methods, reason = "it changes the disk outside the reset paths")] // stale
    fn f() {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_starts_programs_directly() {
        let _ = std::process::Command::new("git");
        let _ = std::fs::remove_file("x");
    }
}
"""

MANIFEST = """[package]
name = "river-pilot-harness"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
libc = "={libc}"
nix = {{ version = "={nix}", features = ["signal"] }}
rustix = {{ version = "={rustix}", features = ["process"] }}
tokio = {{ version = "={tokio}", features = ["process"] }}

[workspace]
"""


def locked_versions():
    """The version of each library the fixture uses as the workspace's own
    crates link it (Cargo.lock), so the fixture proves the paths the workspace
    can reach: a bump that moves a banned function fails here, not silently
    there. A crate of the workspace (no `source`) names a library by name
    alone when the lock holds one version of it, and with its version when
    it holds several."""
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    wanted = ("libc", "nix", "rustix", "tokio")
    locked = {}
    for package in lock["package"]:
        locked.setdefault(package["name"], []).append(package["version"])
    versions = {}
    for package in lock["package"]:
        if "source" in package:
            continue
        for dependency in package.get("dependencies", []):
            name, _, version = dependency.partition(" ")
            if name not in wanted:
                continue
            if not version:
                (version,) = locked[name]
            if versions.setdefault(name, version) != version:
                raise AssertionError(
                    f"the workspace links {name} {versions[name]} and {version}; "
                    "the fixture proves one"
                )
    missing = set(wanted) - versions.keys()
    if missing:
        raise AssertionError(f"no crate of the workspace depends on {sorted(missing)}")
    return versions


# Why a spawn stays raw, the first words of its exception's reason: it needs
# the terminal's process group (terminal), outlives what started it
# (detached), replaces this process (exec), is the agents' tool machinery,
# which owns its own groups and scopes (tool machinery), or is a program run
# to completion within its existing limit that starts nothing, or only what
# its own group ends with it (run to completion), or is a long-lived program
# that its owner holds and ends, whose move to a group of its own is a
# tracked issue the reason names, #N (held). `helper` is the grouping
# helpers' own constructors and signals (to a group, to its leader, or a
# probe of a member), only in HELPERS. Git and gh are
# always `Grouped`; no reason may name them.
CATEGORIES = ("terminal", "detached", "exec", "tool machinery", "run to completion", "held", "helper")
HELPERS = {
    "crates/process/src/unix.rs",
    "crates/process/src/windows.rs",
    "crates/process/src/members.rs",
    "crates/harness/src/environment.rs",
}
GROUP_SIGNALS = {
    "libc::killpg",
    "nix::sys::signal::killpg",
    "rustix::process::kill_process_group",
    "rustix::process::test_kill_process_group",
    # A negative pid signals a group: kill itself is refused.
    "libc::kill",
    "nix::sys::signal::kill",
    "rustix::process::kill_process",
}
ATTRIBUTE = re.compile(r"#!?\[")
REASON = re.compile(r'reason\s*=\s*"((?:[^"\\]|\\.)*)"', re.S)


def attributes(text, items=False):
    """Each attribute in `text` that names clippy::disallowed_methods or
    clippy::disallowed_types, with its line, and with `items` the text that
    follows it, past any further attributes and comments: the item it is on."""
    for start in ATTRIBUTE.finditer(text):
        depth, end = 0, start.end() - 1
        for end in range(start.end() - 1, len(text)):
            depth += {"[": 1, "]": -1}.get(text[end], 0)
            if depth == 0:
                break
        attribute = text[start.start() : end + 1]
        if "clippy::disallowed_methods" in attribute or "clippy::disallowed_types" in attribute:
            line = text.count("\n", 0, start.start()) + 1
            if items:
                yield line, attribute, item_after(text, end + 1)
            else:
                yield line, attribute


def item_after(text, at):
    """The first 80 characters of the item at or after `at`, past whitespace,
    comments and further outer attributes."""
    while True:
        rest = text[at:]
        stripped = rest.lstrip()
        at += len(rest) - len(stripped)
        if stripped.startswith("//"):
            at += stripped.find("\n") if "\n" in stripped else len(stripped)
        elif stripped.startswith("#["):
            depth = 0
            for offset in range(1, len(stripped)):
                depth += {"[": 1, "]": -1}.get(stripped[offset], 0)
                if depth == 0:
                    break
            at += offset + 1
        else:
            return stripped[:80]


# An item an exception may not sit on: a module, which would exempt a whole
# file or block, however its category reads.
MODULE_ITEM = re.compile(r"(pub(\([^)]*\))?\s+)?mod\s")


def exception_problem(path, attribute, item=""):
    """Why an exception attribute in `path`, on `item` (the text after it),
    breaks the policy, or None."""
    flat = re.sub(r"\s+", "", attribute)
    if flat.startswith("#![cfg_attr(test,allow(clippy::disallowed_methods"):
        return None
    if "/tests/" in f"/{path}" and flat.startswith("#![allow(clippy::disallowed_methods"):
        return None
    # Refusing more is never an exception: the reset paths deny the lint.
    if re.match(r"#!?\[deny\(clippy::disallowed_methods\)\]$", flat):
        return None
    if MODULE_WIDE.match(flat):
        if path not in CORE_REMOVALS:
            return "only the core modules that change the disk (CORE_REMOVALS) take a module-wide exception"
        if "disallowed_types" in re.sub(r'reason="(?:[^"\\]|\\.)*"', "", flat):
            return "a module-wide exception never lets the spawn types through"
        if not MODULE_WIDE_FORM.fullmatch(flat):
            return "a module-wide exception is `expect(clippy::disallowed_methods, reason = ...)` and nothing else"
        return None
    if not re.match(r"#\[expect\(clippy::disallowed_(methods|types),", flat):
        return "an exception is `#[expect(clippy::disallowed_methods, reason = ...)]` on its statement"
    if MODULE_ITEM.match(item):
        return "an exception sits on its statement, never on a module"
    reason = REASON.search(attribute)
    if reason is None:
        return "no reason"
    category, _, why = reason.group(1).partition(":")
    if category not in CATEGORIES or not why.strip():
        return f"the reason does not start with one of {CATEGORIES} and a colon, then why: {reason.group(1)!r}"
    if category == "helper" and path not in HELPERS:
        return "only the grouping helpers take `helper`"
    if category == "held" and not re.search(r"#\d+", why):
        return "`held` names the issue that would group it (#N)"
    if re.search(r"\b(git|gh)\b", reason.group(1)):
        return "git and gh are always started with Grouped"
    return None


def spawn_entries(path):
    return {
        entry["path"]
        for entry in tomllib.loads(path.read_text(encoding="utf-8")).get("disallowed-methods", [])
        if "process::Command" in entry["path"]
        or "environment::command" in entry["path"]
        or entry["path"] in GROUP_SIGNALS
    }


def members():
    """Each workspace member's directory."""
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return sorted(Path(package["manifest_path"]).parent for package in json.loads(metadata)["packages"])


def nearest_config(directory):
    """The clippy configuration clippy reads for a crate in `directory`: the
    first clippy.toml or .clippy.toml from it up to the root, or None."""
    for folder in [directory, *directory.parents]:
        for name in ("clippy.toml", ".clippy.toml"):
            if (folder / name).is_file():
                return folder / name
        if folder == ROOT:
            return None
    return None


def lint(crate, config=ROOT):
    """{(line, code)} of what clippy reports in the crate's lib.rs, linted with
    the clippy.toml in `config`."""
    env = {**os.environ, "CLIPPY_CONF_DIR": str(config), "CARGO_TARGET_DIR": str(crate / "target")}
    env.pop("RUSTFLAGS", None)
    result = subprocess.run(
        ["cargo", "clippy", "--offline", "--all-targets", "--message-format=json", "--", "-D", "warnings"],
        cwd=crate,
        env=env,
        capture_output=True,
        text=True,
    )
    reported = set()
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if message.get("reason") != "compiler-message":
            continue
        diagnostic = message["message"]
        code = (diagnostic.get("code") or {}).get("code") or ""
        for span in diagnostic["spans"]:
            if span["is_primary"] and span["file_name"].endswith("src/lib.rs"):
                reported.add((span["line_start"], code))
    if not reported and result.returncode != 0:
        raise AssertionError(f"clippy failed without a diagnostic in lib.rs:\n{result.stderr}")
    return reported, result.returncode


class SpawnLintTests(unittest.TestCase):
    def test_crates_with_their_own_config_carry_the_spawn_ban(self):
        root = spawn_entries(ROOT / "clippy.toml")
        self.assertEqual(
            root,
            {"std::process::Command::new", "tokio::process::Command::new", "river_pilot_harness::environment::command"}
            | GROUP_SIGNALS,
        )
        # Clippy reads only the nearest configuration, walking up from each
        # crate: every crate's must carry the ban.
        for member in members():
            config = nearest_config(member)
            name = config.relative_to(ROOT).as_posix() if config else None
            with self.subTest(crate=member.relative_to(ROOT).as_posix(), config=name):
                self.assertIsNotNone(config, "no clippy.toml reaches this crate")
                self.assertTrue(root <= spawn_entries(config), "clippy reads only the nearest clippy.toml")

    def test_core_refuses_the_spawn_types_where_removals_are_let_through(self):
        types = {
            entry["path"]
            for entry in tomllib.loads((ROOT / "crates/core/clippy.toml").read_text(encoding="utf-8")).get(
                "disallowed-types", []
            )
        }
        self.assertEqual(types, {"std::process::Command", "tokio::process::Command"})

    def test_only_the_pinned_core_modules_let_removals_through(self):
        listed = subprocess.run(
            ["git", "ls-files", "crates/core/src/*.rs"], cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout.split()
        letting = set()
        for path in listed:
            for _, attribute in attributes((ROOT / path).read_text()):
                if MODULE_WIDE.match(re.sub(r"\s+", "", attribute)):
                    letting.add(path)
        self.assertEqual(letting, CORE_REMOVALS, "a module joined or left the list: CORE_REMOVALS may only shrink")

    def test_no_core_module_that_lets_removals_through_starts_or_signals_untyped(self):
        for path in sorted(CORE_REMOVALS):
            with self.subTest(module=path):
                self.assertIsNone(UNTYPED.search((ROOT / path).read_text()))

    def test_the_alias_guard_sees_each_form(self):
        for text in ["type Raw = std::process::Command;", "pub type Raw = Command;", "type Cmd = tokio::process::Command;"]:
            with self.subTest(text=text):
                self.assertIsNotNone(ALIAS.search(text))
        self.assertIsNone(ALIAS.search("type Output = std::process::Output;"))

    def test_no_crate_aliases_a_spawn_type(self):
        listed = subprocess.run(
            ["git", "ls-files", "*.rs"], cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout.split()
        for path in listed:
            with self.subTest(at=path):
                self.assertIsNone(ALIAS.search((ROOT / path).read_text()))

    def test_the_untyped_guard_sees_each_form(self):
        for text in [
            "river_pilot_harness::environment::command(\"ls\")",
            "use river_pilot_harness::environment::{command, grouped};",
            "use river_pilot_harness::environment as env;",
            "unsafe { libc::killpg(1, 0) }",
            "unsafe { libc::kill(-1, 0) }",
            "nix::sys::signal::kill(pid, None)",
            "rustix::process::kill_process(pid, Signal::TERM)",
            "rustix::process::kill_process_group(pid, Signal::TERM)",
            "rustix::process::test_kill_process_group(pid)",
            "use libc::{c_int, kill};\nkill(-1, 9)",
            "use libc as c;",
            "killpg(1, 0)",
            "use river_pilot_harness::environment::{self as env};",
            "use river_pilot_harness::environment::*;",
            "let url = \"https://x\"; libc::kill(-1, 9)",
            "use libc::killpg as signal_group;\nsignal_group(1, 0)",
            "use libc::kill as k;",
            "use libc::{kill as k};",
            "let k = libc::kill;",
            "use nix::sys::signal::kill as k;",
        ]:
            with self.subTest(text=text):
                self.assertIsNotNone(UNTYPED.search(text))
        for text in [
            "river_pilot_harness::environment::grouped(\"ls\")",
            "child.kill()",
            "owned.kill_group()",
            "Grouped::new(\"ls\")",
            "fn skill(x: u8)",
            "pub fn kill(&self, thread_id: &str)",
            "use river_pilot_harness::environment::{self, grouped};",
        ]:
            with self.subTest(text=text):
                self.assertIsNone(UNTYPED.search(text))

    def test_each_exception_says_why_its_spawn_stays_raw(self):
        listed = subprocess.run(
            ["git", "ls-files", "*.rs"], cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout.split()
        seen = 0
        for path in listed:
            for line, attribute, item in attributes((ROOT / path).read_text(), items=True):
                seen += 1
                with self.subTest(at=f"{path}:{line}"):
                    self.assertIsNone(exception_problem(path, attribute, item))
        self.assertGreater(seen, 40)

    def test_a_vague_or_misplaced_exception_is_refused(self):
        def expect(reason):
            return f'#[expect(\n    clippy::disallowed_methods,\n    reason = "{reason}"\n)]'

        good = "crates/daemon/src/x.rs"
        self.assertIsNone(exception_problem(good, expect("detached: the daemon outlives the window")))
        self.assertIsNone(exception_problem(good, expect("run to completion: ps, which starts nothing")))
        self.assertIsNone(exception_problem("crates/process/src/unix.rs", expect("helper: Grouped::new")))
        self.assertIsNone(exception_problem("crates/process/src/windows.rs", expect("helper: Grouped::new")))
        self.assertIsNone(exception_problem("crates/process/src/members.rs", expect("helper: a group kill")))
        self.assertIsNone(
            exception_problem(good, '#![cfg_attr(test, allow(clippy::disallowed_methods, reason = "tests"))]')
        )
        self.assertIsNone(exception_problem("crates/daemon/tests/a.rs", '#![allow(clippy::disallowed_methods)]'))
        self.assertIsNone(exception_problem("crates/core/src/local_history.rs", "#![deny(clippy::disallowed_methods)]"))
        self.assertIsNone(
            exception_problem("crates/core/src/config.rs", '#![expect(clippy::disallowed_methods, reason = "disk")]')
        )
        self.assertIsNone(
            exception_problem(
                "crates/core/src/api_keys.rs",
                '#![cfg_attr(not(target_os = "macos"), expect(clippy::disallowed_methods, reason = "disk"))]',
            )
        )
        self.assertIsNone(
            exception_problem(
                "crates/core/src/keep_awake.rs",
                '#[expect(clippy::disallowed_methods, clippy::disallowed_types, reason = "held: caffeinate (#448)")]',
            )
        )
        for path, attribute in [
            (good, expect("ps: names a process")),
            (good, expect("detached:")),
            (good, expect("")),
            (good, "#[expect(clippy::disallowed_methods)]"),
            (good, '#[allow(clippy::disallowed_methods, reason = "detached: x")]'),
            (good, expect("helper: a constructor")),
            (good, expect("run to completion: git status, which starts nothing")),
            (good, expect("terminal: gh auth login prompts")),
            (good, '#![expect(clippy::disallowed_methods, reason = "it changes the disk")]'),
            ("crates/core/src/new_module.rs", '#![allow(clippy::disallowed_methods, reason = "x")]'),
            ("crates/core/src/new_module.rs", '#![cfg_attr(unix, expect(clippy::disallowed_methods, reason = "x"))]'),
            ("crates/core/src/config.rs", '#![expect(clippy::disallowed_methods, clippy::disallowed_types, reason = "x")]'),
            (
                "crates/core/src/config.rs",
                '#![cfg_attr(unix, expect(clippy::disallowed_methods, reason = "x"), allow(clippy::disallowed_types))]',
            ),
            ("crates/core/src/config.rs", '#![allow(clippy::disallowed_methods, reason = "x")]'),
            ("crates/core/src/config.rs", "#![expect(clippy::disallowed_methods)]"),
            (
                "crates/core/src/config.rs",
                '#![cfg_attr(unix, expect(clippy::disallowed_methods, reason = "x"), allow(clippy::style))]',
            ),
            (good, expect("held: a long-lived program with no issue")),
        ]:
            with self.subTest(attribute=attribute):
                self.assertIsNotNone(exception_problem(path, attribute))
        for item in ["mod tools;", "pub mod tools {", "pub(crate) mod tools;"]:
            with self.subTest(item=item):
                self.assertIsNotNone(exception_problem(good, expect("run to completion: ps, which starts nothing"), item))
        self.assertIsNone(exception_problem(good, expect("run to completion: ps, which starts nothing"), "let modified = 1;"))

    def test_the_item_after_an_attribute_is_found_past_comments_and_attributes(self):
        text = '#[expect(clippy::disallowed_methods, reason = "x")]\n// why\n#[cfg(unix)]\nmod tools;\n'
        ((_, _, item),) = attributes(text, items=True)
        self.assertTrue(item.startswith("mod tools;"), item)

    def test_clippy_refuses_each_raw_spawn_and_each_stale_exception(self):
        if shutil.which("cargo") is None:
            self.skipTest("no cargo")
        expected = set()
        for number, text in enumerate(LIB.splitlines(), start=1):
            if text.rstrip().endswith("// raw"):
                expected.add((number, "clippy::disallowed_methods"))
            elif text.rstrip().endswith("// stale"):
                expected.add((number, "unfulfilled_lint_expectations"))
        self.assertGreaterEqual(len(expected), 15)
        with tempfile.TemporaryDirectory(prefix="spawn-lint-") as folder:
            crate = Path(folder)
            (crate / "src").mkdir()
            (crate / "src" / "lib.rs").write_text(LIB)
            (crate / "Cargo.toml").write_text(MANIFEST.format(**locked_versions()))
            shutil.copy(ROOT / "rust-toolchain.toml", crate / "rust-toolchain.toml")
            # The workspace's lock, so Tokio's dependencies resolve offline to
            # the versions it pins, a since-yanked one included.
            shutil.copy(ROOT / "Cargo.lock", crate / "Cargo.lock")
            reported, code = lint(crate)
        self.assertNotEqual(code, 0)
        self.assertEqual(sorted(reported), sorted(expected))

    def test_core_refuses_each_raw_spawn_type_where_removals_are_let_through(self):
        if shutil.which("cargo") is None:
            self.skipTest("no cargo")
        expected = set()
        for number, text in enumerate(CORE_LIB.splitlines(), start=1):
            mark = text.rstrip()
            if mark.endswith("// type") or mark.endswith("// both"):
                expected.add((number, "clippy::disallowed_types"))
            if mark.endswith("// raw") or mark.endswith("// both"):
                expected.add((number, "clippy::disallowed_methods"))
            if mark.endswith("// stale"):
                expected.add((number, "unfulfilled_lint_expectations"))
        self.assertGreaterEqual(len(expected), 10)
        with tempfile.TemporaryDirectory(prefix="spawn-lint-core-") as folder:
            crate = Path(folder)
            (crate / "src").mkdir()
            (crate / "src" / "lib.rs").write_text(CORE_LIB)
            (crate / "Cargo.toml").write_text(MANIFEST.format(**locked_versions()))
            shutil.copy(ROOT / "rust-toolchain.toml", crate / "rust-toolchain.toml")
            # The workspace's lock, so Tokio's dependencies resolve offline to
            # the versions it pins, a since-yanked one included.
            shutil.copy(ROOT / "Cargo.lock", crate / "Cargo.lock")
            reported, code = lint(crate, ROOT / "crates/core")
        self.assertNotEqual(code, 0)
        self.assertEqual(sorted(reported), sorted(expected))


if __name__ == "__main__":
    if not re.fullmatch(r"\d+\.\d+(\.\d+)?", tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]):
        sys.exit("rust-toolchain.toml pins no version")
    unittest.main()
