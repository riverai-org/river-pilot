use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::made_images::{MAX_KEPT, MAX_NAMED, copy_name, keep, made_since, named_images, sniff};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n rest of a picture";

#[test]
fn a_command_names_the_pictures_it_writes_and_prints() {
    let named = named_images(
        "python render.py --out=out/frame.png && cp a.JPG b.webp",
        "Saved out/frame.png.\nwrote ~/shots/home.gif: done\nsee https://example.com/x.png",
    );
    assert_eq!(
        named,
        ["out/frame.png", "a.JPG", "b.webp", "~/shots/home.gif"]
    );
}

#[test]
fn a_glob_a_variable_or_a_bare_extension_is_no_picture() {
    assert!(named_images("ls assets/*.png $OUT.png .png dir/.png", "").is_empty());
}

#[test]
fn names_are_bounded() {
    let command = (0..MAX_NAMED + 5)
        .map(|n| format!("{n}.png "))
        .collect::<String>();
    assert_eq!(named_images(&command, "").len(), MAX_NAMED);
}

#[test]
fn the_bytes_say_what_a_picture_is() {
    assert_eq!(sniff(PNG), Some("image/png"));
    assert_eq!(sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
    assert_eq!(sniff(b"GIF89a..."), Some("image/gif"));
    assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
    assert_eq!(sniff(b"<svg></svg>"), None);
}

#[test]
fn only_pictures_written_since_the_call_started_count() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    fs_err::create_dir_all(workspace.path().join("out"))?;
    fs_err::write(workspace.path().join("out/frame.png"), PNG)?;
    fs_err::write(workspace.path().join("fake.png"), b"not a picture")?;
    let named = [
        "out/frame.png",
        "fake.png",
        "missing.png",
        "./out/frame.png",
    ]
    .map(String::from);

    let before = SystemTime::now() - Duration::from_secs(5);
    let made = made_since(workspace.path(), None, before, &named);
    assert_eq!(made.len(), 1, "one real picture, once: {made:?}");
    assert_eq!(made[0].media_type, "image/png");
    assert_eq!(made[0].bytes, PNG);
    assert!(made[0].path.ends_with("out/frame.png"));

    // Written well before the call: a listing of old pictures shows none of them.
    let after = SystemTime::now() + Duration::from_secs(60);
    assert!(made_since(workspace.path(), None, after, &named).is_empty());
    Ok(())
}

#[test]
fn a_home_path_needs_a_home_and_kept_pictures_are_bounded() -> Result<()> {
    let home = tempfile::tempdir()?;
    let named: Vec<String> = (0..MAX_KEPT + 2)
        .map(|n| {
            fs_err::write(home.path().join(format!("{n}.png")), PNG)?;
            Ok(format!("~/{n}.png"))
        })
        .collect::<Result<_>>()?;
    let since = SystemTime::now() - Duration::from_secs(5);
    assert!(made_since(home.path(), None, since, &named).is_empty());
    assert_eq!(
        made_since(home.path(), Some(home.path()), since, &named).len(),
        MAX_KEPT
    );
    Ok(())
}

#[test]
fn copies_are_kept_under_hashed_names_with_the_files_own_names() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    fs_err::write(workspace.path().join("frame.png"), PNG)?;
    let since = SystemTime::now() - Duration::from_secs(5);
    let made = made_since(workspace.path(), None, since, &["frame.png".to_owned()]);
    let captures = tempfile::tempdir()?;
    let directory = captures.path().join("thread");
    fs_err::create_dir_all(&directory)?;
    let attachments = keep(&directory, "call/../1", &made)?;
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].name, "frame.png");
    assert_eq!(attachments[0].media_type, "image/png");
    let copy = directory.join(copy_name("call/../1", 0, "image/png"));
    assert_eq!(attachments[0].path, copy.to_string_lossy());
    assert_eq!(fs_err::read(&copy)?, PNG);
    assert_ne!(
        copy_name("call", 0, "image/png"),
        copy_name("call", 1, "image/png")
    );
    Ok(())
}

#[test]
fn a_shell_call_that_never_ran_reads_nothing() {
    use river_pilot_harness::Item;
    let arguments = r#"{"command":"convert secret.png crop.png"}"#;
    let ran = |exit_code| {
        let mut item = Item::tool_output("call", "", false);
        if let Item::FunctionCallOutput(output) = &mut item {
            output.exit_code = exit_code;
        }
        item
    };
    let pictures = |item: &Item| crate::agent::shell_pictures_for_test("bash", arguments, item);
    assert_eq!(
        pictures(&ran(Some(0))),
        Some(vec!["secret.png".to_owned(), "crop.png".to_owned()])
    );
    // A command that ran and failed may still have written a picture.
    assert!(pictures(&ran(Some(1))).is_some());
    // Declined, cut off, untranslatable, or ended by a signal or the timeout.
    for refused in [
        Item::tool_output("call", "Declined by the user.", true),
        Item::tool_output(
            "call",
            "Error: your response hit the output token limit",
            true,
        ),
        ran(None),
    ] {
        assert_eq!(pictures(&refused), None);
    }
    assert_eq!(
        crate::agent::shell_pictures_for_test("read_file", arguments, &ran(Some(0))),
        None
    );
}
