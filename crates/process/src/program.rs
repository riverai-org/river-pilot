//! A program named without a slash, found in this process along the PATH a
//! command sets, as execvp would find it in the child, so that the command
//! starts by posix_spawn rather than by fork.
//!
//! std starts a command whose environment sets PATH and whose program has no
//! slash by fork and execvp, never by posix_spawn (Rust 1.97,
//! `library/std/src/sys/process/unix/unix.rs`: `env_saw_path() &&
//! !program_is_path()`), since posix_spawnp would search this process's PATH
//! rather than the child's. A fork copies this process's address space map:
//! from a process of 1 GiB that is some 70 ms a command on Linux, against
//! 0.5 ms for posix_spawn, and the daemon runs every git and gh with the
//! login shell's PATH (`river_pilot_harness::environment`). Named by the absolute
//! path found here, the command starts by posix_spawn.
//!
//! The search runs for every command, as execvp's would at exec: a program
//! installed earlier on PATH is the next command's. It costs some 10 to
//! 30 µs, against the spawn's 500. Where execvp could do something a
//! posix_spawn of the path would not, the name is left to execvp, with two
//! known exceptions on Linux, where exec fails with ENOENT for a file found
//! runnable: an ELF whose loader (`PT_INTERP`) is missing, and a `#!`
//! script whose interpreter is a script whose own interpreter is missing
//! (`runs_as_it_is` looks one level deep). execvp goes on along PATH past
//! either; the command named by the path fails with `NotFound`, as a shell
//! running it would.

#[cfg(unix)]
use std::{
    ffi::OsStr,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

#[cfg(windows)]
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

/// `program` found along `path`: the first entry of `path` holding a regular
/// file of that name this process may execute, as execvp searches. `None`,
/// leaving the name to execvp, when:
/// - `program` has a slash or is empty;
/// - no entry holds it;
/// - an entry that is empty or relative comes before the match: execvp would
///   look there relative to the child's directory;
/// - looking at an entry fails other than as execvp passes over (glibc's:
///   ENOENT, ENOTDIR, EACCES, ESTALE, ENODEV, ETIMEDOUT): execvp would stop
///   there with that error (ELOOP, say);
/// - the match is not a file exec runs as it is (`runs_as_it_is`): execvp
///   runs an executable without a `#!` line with `/bin/sh`, on ENOEXEC,
///   where posix_spawn fails.
#[cfg(unix)]
pub fn find(program: &OsStr, path: &OsStr) -> Option<PathBuf> {
    if program.is_empty() || program.as_bytes().contains(&b'/') {
        return None;
    }
    for entry in path.as_bytes().split(|byte| *byte == b':') {
        let entry = Path::new(OsStr::from_bytes(entry));
        if !entry.is_absolute() {
            return None;
        }
        let candidate = entry.join(program);
        match std::fs::metadata(&candidate) {
            Ok(metadata) if metadata.is_file() && executable(&candidate) => {
                return runs_as_it_is(&candidate).then_some(candidate);
            }
            // A directory, or a file that may not be executed: execve says
            // EACCES, which execvp passes over.
            Ok(_) => {}
            Err(error) if passed_over(&error) => {}
            Err(_) => return None,
        }
    }
    None
}

/// The errors glibc's execvp passes over to the next entry of PATH.
#[cfg(unix)]
fn passed_over(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::ENOENT
                | libc::ENOTDIR
                | libc::EACCES
                | libc::ESTALE
                | libc::ENODEV
                | libc::ETIMEDOUT
        )
    )
}

/// Whether this process may execute `file`, by its effective ids, as execve
/// checks.
#[cfg(unix)]
fn executable(file: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(file.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `name` is a valid C string; `faccessat` takes no other memory.
    unsafe { libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
}

/// How much of a file exec reads to tell its format and a `#!` line's
/// interpreter: the kernel's own, copied, not a limit of this code. Linux's
/// `BINPRM_BUF_SIZE` (`include/uapi/linux/binfmts.h`, 256 since 5.1), whose
/// `binfmt_script` refuses a `#!` line it cannot read whole; XNU's
/// `IMG_SHSIZE` (`bsd/sys/imgact.h`, 512), whose `exec_shell_imgact` refuses
/// one with no newline within it.
#[cfg(all(unix, target_os = "macos"))]
const HEADER: u64 = 512;
#[cfg(all(unix, not(target_os = "macos")))]
const HEADER: u64 = 256;

/// The first bytes of `file`, up to `HEADER`, or `None` when it cannot be
/// read. Opened without blocking, so a FIFO that took the file's place
/// meanwhile cannot hold this up.
#[cfg(unix)]
fn header(file: &Path) -> Option<Vec<u8>> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(file)
        .ok()?;
    let mut header = Vec::new();
    opened.take(HEADER).read_to_end(&mut header).ok()?;
    Some(header)
}

/// Whether `header` starts this system's executable image: ELF on Linux;
/// Mach-O, thin or universal, on macOS.
#[cfg(unix)]
fn is_image(header: &[u8]) -> bool {
    let Some(start) = header.first_chunk::<4>() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    let images: &[[u8; 4]] = &[
        [0xfe, 0xed, 0xfa, 0xce],
        [0xce, 0xfa, 0xed, 0xfe],
        [0xfe, 0xed, 0xfa, 0xcf],
        [0xcf, 0xfa, 0xed, 0xfe],
        [0xca, 0xfe, 0xba, 0xbe],
        [0xbe, 0xba, 0xfe, 0xca],
    ];
    #[cfg(not(target_os = "macos"))]
    let images: &[[u8; 4]] = &[*b"\x7fELF"];
    images.contains(start)
}

/// Whether exec runs `file` as it is, with no help from execvp: this
/// system's executable image, or a `#!` script whose interpreter, named in
/// full on a line within the header exec reads, is an absolute path to a
/// file this process may execute that exec runs in turn: an image, or on
/// Linux, which runs a script as an interpreter, also a `#!` script. Any
/// other file is left to execvp, which runs an executable without a `#!`
/// line with `/bin/sh`, and, on Linux, goes on along PATH past a script
/// whose interpreter is missing.
#[cfg(unix)]
fn runs_as_it_is(file: &Path) -> bool {
    let Some(header) = header(file) else {
        return false;
    };
    if is_image(&header) {
        return true;
    }
    let Some(line) = header.strip_prefix(b"#!") else {
        return false;
    };
    // The whole line, so the interpreter's name is not cut short.
    let Some(end) = line.iter().position(|byte| *byte == b'\n') else {
        return false;
    };
    let line = &line[..end];
    let start = line
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(line.len());
    let name = &line[start..];
    let name = &name[..name
        .iter()
        .position(|byte| matches!(byte, b' ' | b'\t' | 0))
        .unwrap_or(name.len())];
    let interpreter = Path::new(OsStr::from_bytes(name));
    if !interpreter.is_absolute()
        || !std::fs::metadata(interpreter).is_ok_and(|metadata| metadata.is_file())
        || !executable(interpreter)
    {
        return false;
    }
    let Some(header) = self::header(interpreter) else {
        return false;
    };
    is_image(&header) || (cfg!(target_os = "linux") && header.starts_with(b"#!"))
}

/// Resolves `program` along `path` on Windows using `PATHEXT` (defaulting to
/// `.COM;.EXE;.BAT;.CMD`), returning `None` if `program` is empty, contains a
/// path separator, or encounters a relative entry before matching.
#[cfg(windows)]
pub fn find(program: &OsStr, path: &OsStr) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let text = program.to_string_lossy();
    if text.contains('/') || text.contains('\\') || text.contains(':') {
        return None;
    }
    let pathext_raw = std::env::var_os("PATHEXT")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"));
    let exts: Vec<String> = pathext_raw
        .to_string_lossy()
        .split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let has_ext = Path::new(program).extension().is_some();

    for entry in std::env::split_paths(path) {
        if entry.as_os_str().is_empty() {
            continue;
        }
        if !entry.is_absolute() {
            return None;
        }
        if has_ext {
            let candidate = entry.join(program);
            if std::fs::metadata(&candidate).is_ok_and(|meta| meta.is_file()) {
                return Some(candidate);
            }
        }
        for ext in &exts {
            let mut file_name = OsString::from(program);
            file_name.push(ext);
            let candidate = entry.join(&file_name);
            if std::fs::metadata(&candidate).is_ok_and(|meta| meta.is_file()) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn finds_program_with_pathext_along_windows_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cmd_path = dir.path().join("hello.cmd");
        std::fs::write(&cmd_path, "@echo off\r\necho hi\r\n").expect("write cmd");
        let path = std::env::join_paths([dir.path()]).expect("join paths");
        assert_eq!(
            find(OsStr::new("hello"), &path).map(|p| p.to_string_lossy().to_ascii_lowercase()),
            Some(cmd_path.to_string_lossy().to_ascii_lowercase())
        );
        assert_eq!(
            find(OsStr::new("hello.cmd"), &path).map(|p| p.to_string_lossy().to_ascii_lowercase()),
            Some(cmd_path.to_string_lossy().to_ascii_lowercase())
        );
        assert_eq!(find(OsStr::new("missing"), &path), None);
        assert_eq!(find(OsStr::new(r".\hello"), &path), None);

        // Windows PATH frequently contains empty segments (`;;`); skip them.
        let mut with_empty = OsString::from(r"C:\Windows\System32;;");
        with_empty.push(&path);
        assert_eq!(
            find(OsStr::new("hello"), &with_empty)
                .map(|p| p.to_string_lossy().to_ascii_lowercase()),
            Some(
                dir.path()
                    .join("hello.cmd")
                    .to_string_lossy()
                    .to_ascii_lowercase()
            )
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{ffi::OsString, os::unix::fs::PermissionsExt};

    use super::*;

    /// A directory of the test's own.
    struct Dir(tempfile::TempDir);

    impl Dir {
        fn new() -> Self {
            Self(tempfile::tempdir().expect("a directory"))
        }

        fn path(&self) -> &Path {
            self.0.path()
        }

        /// `name` in it, holding `body`, with `mode`. Written by a shell of
        /// its own, as `river_pilot_harness::fixture::executable` does: a child
        /// another test forks meanwhile would hold a descriptor this process
        /// wrote it through until it execs, and running the file would fail
        /// with ETXTBSY.
        fn write(&self, name: &str, body: &str, mode: u32) -> PathBuf {
            use std::io::Write;

            let file = self.path().join(name);
            let mut writer = std::process::Command::new("/bin/sh")
                .args(["-c", "cat > \"$1\" && chmod \"$2\" \"$1\"", "sh"])
                .arg(&file)
                .arg(format!("{mode:o}"))
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("starting the shell that writes it");
            writer
                .stdin
                .take()
                .expect("its stdin")
                .write_all(body.as_bytes())
                .expect("writing the file");
            assert!(writer.wait().expect("its end").success(), "writing {name}");
            file
        }

        /// A `#!/bin/sh` program `name` in it.
        fn script(&self, name: &str, mode: u32) -> PathBuf {
            self.write(name, "#!/bin/sh\nexit 0\n", mode)
        }
    }

    fn joined(dirs: &[&Path]) -> OsString {
        let mut path = OsString::new();
        for (index, dir) in dirs.iter().enumerate() {
            if index > 0 {
                path.push(":");
            }
            path.push(dir);
        }
        path
    }

    /// The first entry holding a regular file of the name that may be
    /// executed wins, as with execvp: a directory, a file that may not be
    /// executed, an entry that is a file, and an entry that may not be
    /// searched, before it, are passed over; a symbolic link is found by its
    /// own path.
    #[test]
    fn a_program_is_the_first_runnable_match_along_the_path() {
        let [directory, not_executable, unsearchable, linked, second] =
            [(); 5].map(|()| Dir::new());
        std::fs::create_dir(directory.path().join("prog")).expect("a directory of the name");
        not_executable.script("prog", 0o644);
        let an_entry_that_is_a_file = not_executable.script("plain-file", 0o644);
        let hidden = unsearchable.script("prog", 0o755);
        std::fs::set_permissions(unsearchable.path(), std::fs::Permissions::from_mode(0o000))
            .expect("making it unsearchable");
        let target = second.script("real", 0o755);
        let link = linked.path().join("prog");
        std::os::unix::fs::symlink(&target, &link).expect("a symbolic link");
        second.script("prog", 0o755);
        let path = joined(&[
            directory.path(),
            not_executable.path(),
            &an_entry_that_is_a_file,
            unsearchable.path(),
            linked.path(),
            second.path(),
        ]);
        let found = find(OsStr::new("prog"), &path);
        std::fs::set_permissions(unsearchable.path(), std::fs::Permissions::from_mode(0o755))
            .expect("making it searchable again");
        // SAFETY: `geteuid` takes no memory.
        let root = unsafe { libc::geteuid() } == 0;
        // Root searches any directory, as execvp would as root.
        assert_eq!(found, Some(if root { hidden } else { link }));
    }

    /// A name with a slash, an empty one, a program on no entry, an entry
    /// execvp would look at relative to the child's directory before any
    /// match, and an error execvp stops at, all leave the name to execvp.
    #[test]
    fn a_name_execvp_would_treat_otherwise_is_left_alone() {
        let dir = Dir::new();
        dir.script("prog", 0o755);
        let path = joined(&[dir.path()]);
        assert_eq!(find(OsStr::new("./prog"), &path), None);
        assert_eq!(find(OsStr::new(""), &path), None);
        assert_eq!(find(OsStr::new("missing"), &path), None);
        let mut relative_first = OsString::from("relative:");
        relative_first.push(dir.path());
        assert_eq!(find(OsStr::new("prog"), &relative_first), None);
        let mut empty_first = OsString::from(":");
        empty_first.push(dir.path());
        assert_eq!(find(OsStr::new("prog"), &empty_first), None);
        // After the match, a relative entry is never looked at.
        let mut relative_after = joined(&[dir.path()]);
        relative_after.push(":relative");
        assert_eq!(
            find(OsStr::new("prog"), &relative_after),
            Some(dir.path().join("prog"))
        );
        // A symbolic link that loops: glibc's execvp stops at ELOOP.
        let looping = Dir::new();
        std::os::unix::fs::symlink(looping.path().join("prog"), looping.path().join("prog"))
            .expect("a looping link");
        assert_eq!(
            find(OsStr::new("prog"), &joined(&[looping.path(), dir.path()])),
            None
        );
    }

    /// Each search looks again: a program installed earlier on PATH than
    /// the one found before is the next command's, and one that went away
    /// is not.
    #[test]
    fn each_search_finds_what_is_there_now() {
        let [earlier, later] = [(); 2].map(|()| Dir::new());
        let in_later = later.script("prog", 0o755);
        let path = joined(&[earlier.path(), later.path()]);
        let name = OsStr::new("prog");
        assert_eq!(find(name, &path), Some(in_later.clone()));
        let in_earlier = earlier.script("prog", 0o755);
        assert_eq!(find(name, &path), Some(in_earlier.clone()));
        let mut grouped = crate::Grouped::with_path("prog", &path);
        assert_eq!(grouped.as_std_mut().get_program(), in_earlier.as_os_str());
        std::fs::remove_file(&in_earlier).expect("removing it");
        assert_eq!(find(name, &path), Some(in_later.clone()));
        std::fs::remove_file(&in_later).expect("removing it");
        assert_eq!(find(name, &path), None);
    }

    /// A grouped command run with a PATH is named by the program found
    /// along it, so its program is a path, which std starts by posix_spawn;
    /// it runs with that PATH, for the programs it starts in turn, and its
    /// `$0` is the name it was given, as before.
    #[test]
    fn a_grouped_command_with_a_path_names_the_program_found() {
        let dir = Dir::new();
        let found = dir.write("hello", "#!/bin/sh\nprintf \"$PATH\"\n", 0o755);
        let path = joined(&[dir.path(), Path::new("/usr/bin"), Path::new("/bin")]);
        let mut grouped = crate::Grouped::with_path("hello", &path);
        assert_eq!(grouped.as_std_mut().get_program(), found.as_os_str());
        let output = grouped
            .output_blocking(None, crate::Leftovers::Kill)
            .expect("running it");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, path.as_bytes());
        let mut shell = crate::Grouped::with_path("sh", "/bin:/usr/bin");
        shell.args(["-c", "printf %s \"$0\""]);
        assert!(Path::new(shell.as_std_mut().get_program()).is_absolute());
        let output = shell
            .output_blocking(None, crate::Leftovers::Kill)
            .expect("running sh");
        assert_eq!(output.stdout, b"sh");
    }

    /// A file exec would not run as it is keeps its name, so execvp runs it
    /// as before: an executable without a `#!` line, which execvp runs with
    /// `/bin/sh`; a `#!` line whose interpreter is missing, relative, cut
    /// short, or (on macOS) a script. A script of a real interpreter, and a
    /// binary of the system's own, are found.
    #[test]
    fn a_file_exec_would_not_run_as_it_is_is_left_to_execvp() {
        let dir = Dir::new();
        dir.write("plain", "printf 'ran by sh'\n", 0o755);
        let path = joined(&[dir.path(), Path::new("/usr/bin"), Path::new("/bin")]);
        assert_eq!(find(OsStr::new("plain"), &path), None);
        let mut grouped = crate::Grouped::with_path("plain", &path);
        assert_eq!(grouped.as_std_mut().get_program(), OsStr::new("plain"));
        let output = grouped
            .output_blocking(None, crate::Leftovers::Kill)
            .expect("running it");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"ran by sh");
        let only = |name: &str| find(OsStr::new(name), &joined(&[dir.path()]));
        dir.write("missing", "#!/nonexistent/interpreter\n", 0o755);
        assert_eq!(only("missing"), None);
        dir.write("relative", "#!bin/sh\n", 0o755);
        assert_eq!(only("relative"), None);
        dir.write("long", &format!("#!/bin/{}\n", "s".repeat(600)), 0o755);
        assert_eq!(only("long"), None);
        // A carriage return is part of the name, to exec: `/bin/sh\r`.
        dir.write("crlf", "#!/bin/sh\r\nexit 0\r\n", 0o755);
        assert_eq!(only("crlf"), None);
        let interpreter = dir.write("interpreter", "#!/bin/sh\nexec /bin/sh \"$@\"\n", 0o755);
        dir.write(
            "nested",
            &format!("#!{}\nexit 0\n", interpreter.display()),
            0o755,
        );
        let nested = only("nested");
        if cfg!(target_os = "macos") {
            assert_eq!(nested, None);
        } else {
            assert_eq!(nested, Some(dir.path().join("nested")));
        }
        let script = dir.write("script", "#! /usr/bin/env sh\nexit 0\n", 0o755);
        assert_eq!(only("script"), Some(script));
        assert_eq!(
            find(OsStr::new("sh"), OsStr::new("/bin")),
            Some(PathBuf::from("/bin/sh"))
        );
    }

    /// Setting PATH again after the program was found along the one given is
    /// a mistake a debug build catches.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "PATH set again")]
    fn setting_path_again_after_it_was_given_is_caught() {
        crate::Grouped::with_path("sh", "/bin:/usr/bin").envs([("PATH", "/tmp")]);
    }

    /// On Linux, execvp goes on along PATH past a script whose interpreter
    /// is missing: the name is left to it, and the next program runs, as
    /// before.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_script_whose_interpreter_is_missing_is_passed_over_as_before() {
        let [broken, working] = [(); 2].map(|()| Dir::new());
        broken.write("prog", "#!/nonexistent/interpreter\n", 0o755);
        working.write("prog", "#!/bin/sh\nprintf working\n", 0o755);
        let path = joined(&[broken.path(), working.path()]);
        assert_eq!(find(OsStr::new("prog"), &path), None);
        let output = crate::Grouped::with_path("prog", &path)
            .output_blocking(None, crate::Leftovers::Kill)
            .expect("running it");
        assert_eq!(output.stdout, b"working");
    }
}
