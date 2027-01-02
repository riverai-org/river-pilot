use std::collections::BTreeSet;

use anyhow::Result;
use base64::Engine as _;
use serde_json::json;

use crate::{
    action::Actor,
    markdown_images::{capture, extract_local_image_refs},
    model::Workspace,
    session::{CallPolicy, Request, handle, handle_in_with_session_policy},
    session_tests::core,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01";
const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\"><rect width=\"8\" height=\"8\"/></svg>";

fn workspace(cwd: &str) -> Workspace {
    Workspace {
        cwd: cwd.to_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn create_thread(core: &crate::app::Core, title: &str, cwd: &str) -> Result<crate::model::Thread> {
    let id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, title, workspace(cwd))
}

/// An image's path may start with every name the file tools take for their
/// thread's temporary directory, and with no other.
#[test]
fn an_image_is_found_by_the_names_of_the_threads_tmpdir() {
    let cwd = std::env::temp_dir().join("repo");
    let tmpdir = std::env::temp_dir().join("own");
    let resolve = |path: &str, tmpdir: Option<&std::path::Path>| {
        crate::markdown_images::resolve_ref_path(path, cwd.to_str().unwrap(), tmpdir)
    };
    let own = tmpdir.join("plot.png");
    let told = format!("{}/plot.png", river_pilot_harness::tmpdir::NAME);
    for path in [told.as_str(), "$TMPDIR/plot.png", "${TMPDIR}/plot.png"] {
        assert_eq!(resolve(path, Some(&tmpdir)), own, "{path}");
        assert_eq!(resolve(path, None), cwd.join(path), "{path}");
    }
    for path in ["${env:TMPDIR}/plot.png", "$Env:tmpdir/plot.png"] {
        assert_eq!(resolve(path, Some(&tmpdir)) == own, cfg!(windows), "{path}");
    }
    for path in [
        "$TMPDIRS/plot.png",
        "$env:TMPDIRS/plot.png",
        "$env:TEMP/plot.png",
    ] {
        assert_eq!(resolve(path, Some(&tmpdir)), cwd.join(path), "{path}");
    }
}

/// A captured image is read back by such a name, which is no path as it is:
/// `$env:TMPDIR` has a colon in it. It is captured from elsewhere, as these
/// tests keep a thread's directory in the data root, where images are refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_captured_image_is_read_back_by_a_name_of_the_threads_tmpdir() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let cwd = workspace.path().to_string_lossy().into_owned();
    let thread = create_thread(&core, "Thread", &cwd)?;
    fs_err::write(workspace.path().join("plot.png"), PNG)?;
    capture(&core, &thread.id, vec!["![Plot](plot.png)".to_owned()]).await;
    fs_err::remove_file(workspace.path().join("plot.png"))?;
    let written = r"$env:TMPDIR\_out\plot.png";
    for (kept, path) in [
        ("$TMPDIR/plot.png", "$TMPDIR/plot.png"),
        ("$env:TMPDIR/plot.png", "$env:TMPDIR/plot.png"),
        (written, written),
        // As a phone asks for it.
        (written, r"$env:TMPDIR_out\plot.png"),
    ] {
        let renamed = core.state.store.lock().conn.execute(
            "UPDATE image_captures SET ref_path=?1 WHERE thread_id=?2",
            [kept, thread.id.as_str()],
        )?;
        assert_eq!(renamed, 1);
        let request = Request::ReadImage {
            path: path.to_owned(),
            cwd: cwd.clone(),
            host: None,
            known: None,
        };
        let reply = handle(&core, Actor::User, request).await?;
        let url = reply["url"].as_str().unwrap_or_default();
        assert!(url.starts_with("data:image/png;base64,"), "{path}");
    }
    Ok(())
}

#[test]
fn extracts_local_markdown_image_refs_and_skips_code_and_urls() {
    let md = r#"
Here is an outside SVG:
![Pipeline](/home/user/scratch/pipeline_simple.svg)
And a relative plot with parens and title:
![Chart (v2)](out/plot_(1).png "Loss curve")
Angle-bracketed path with spaces:
![Spaced](</tmp/my charts/loss_50%_drop.png>)
File URL:
![Local](file:///tmp/chart%201.png#frag)
Windows drive:
![Win](C:/Users/ada/shot.png)
Windows backslash with dotted temp dir:
![WinDot](C:\Users\runneradmin\AppData\Local\Temp\.tmpTqEzsE\pipeline_simple.svg)
Windows double-escaped backslash:
![WinDouble](C:\\Users\\ada\\.config\\shot.png)
Windows relative backslash:
![WinRel](.\_out\chart.png)
Windows home backslash:
![WinHome](~\.config\shot.png)
Windows thread temp folder backslash:
![WinTmp]($env:TMPDIR\_out\plot.png) and ![WinTmpBraces](${env:TMPDIR}\.out\plot.png)
Windows escaped parens:
![WinParen](C:\Users\ada\dir\file\(1\).png)
Windows angle-bracketed backslash path:
![WinAngle](<C:\Users\my user\.cache\plot-1.png>)
Windows reference-style definition:
![WinRef][winshot]
Windows multiline reference-style definition:
![WinMulti][winmulti]
Skipped remote & data URLs:
![Web](https://example.com/a.png)
![Data](data:image/png;base64,iVBORw==)
Skipped inline code: `![Inline](/tmp/inline.png)`
```markdown
![Fenced](/tmp/fenced.png)
```
~~~
![Tilde](/tmp/tilde.png)
~~~
After fence:
![Real]($TMPDIR/after.png)
Reference-style:
![Ref][diagram]

[diagram]: /home/user/scratch/ref_diagram.svg
[winshot]: C:\Users\ada\.config\ref-shot.png
[winmulti]:
  C:\scratch\.plots\multi-shot.png
"#;
    assert_eq!(
        extract_local_image_refs(md),
        vec![
            "/home/user/scratch/pipeline_simple.svg",
            "out/plot_(1).png",
            "/tmp/my charts/loss_50%_drop.png",
            "/tmp/chart 1.png",
            "C:/Users/ada/shot.png",
            r"C:\Users\runneradmin\AppData\Local\Temp\.tmpTqEzsE\pipeline_simple.svg",
            r"C:\Users\ada\.config\shot.png",
            r".\_out\chart.png",
            r"~\.config\shot.png",
            r"$env:TMPDIR\_out\plot.png",
            r"${env:TMPDIR}\.out\plot.png",
            r"C:\Users\ada\dir\file(1).png",
            r"C:\Users\my user\.cache\plot-1.png",
            r"C:\Users\ada\.config\ref-shot.png",
            r"C:\scratch\.plots\multi-shot.png",
            "$TMPDIR/after.png",
            "/home/user/scratch/ref_diagram.svg",
        ]
    );
}

/// A phone asks for an image by the path CommonMark leaves of a Windows one,
/// without the backslash before punctuation that the window puts back, and
/// gets it, but never instead of an image that really has that path.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_reads_an_image_whose_windows_path_lost_a_backslash() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let cwd = workspace.path().to_string_lossy().into_owned();
    let thread = create_thread(&core, "Thread", &cwd)?;
    // On Unix files with backslashes in their names.
    let (written, left) = (r".\_out\plot.png", r"._out\plot.png");
    let image = |last: &str| [PNG, last.as_bytes()].concat();
    let show = async |path: &str, last: &str| -> Result<()> {
        let file = workspace.path().join(path);
        fs_err::create_dir_all(file.parent().unwrap())?;
        fs_err::write(&file, image(last))?;
        capture(&core, &thread.id, vec![format!("![Plot]({path})")]).await;
        fs_err::remove_file(&file)?;
        Ok(())
    };
    let shown = async |path: &str| -> Result<Vec<u8>> {
        let request = Request::ReadImage {
            path: path.to_owned(),
            cwd: cwd.clone(),
            host: None,
            known: None,
        };
        let reply = handle(&core, Actor::Peer("phone".into()), request).await?;
        let url = reply["url"].as_str().unwrap_or_default();
        let encoded = url
            .strip_prefix("data:image/png;base64,")
            .expect("png data URL");
        Ok(base64::engine::general_purpose::STANDARD.decode(encoded)?)
    };
    for last in ["first", "drawn again"] {
        show(written, last).await?;
        assert_eq!(shown(written).await?, image(last));
        assert_eq!(shown(left).await?, image(last));
    }
    show(left, "another").await?;
    show(written, "last").await?;
    assert_eq!(shown(written).await?, image("last"));
    assert_eq!(shown(left).await?, image("another"));

    // An image is not found by that path from another workspace.
    show(r".\_out\ours.png", "ours").await?;
    let elsewhere = tempfile::tempdir()?;
    let request = Request::ReadImage {
        path: r"._out\ours.png".to_owned(),
        cwd: elsewhere.path().to_string_lossy().into_owned(),
        host: None,
        known: None,
    };
    let reply = handle(&core, Actor::Peer("phone".into()), request).await;
    assert!(reply.is_err());
    assert_eq!(shown(r"._out\ours.png").await?, image("ours"));

    // On Windows the temporary directory's own name starts with a dot.
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("plot.png").display().to_string();
    show(&path, "scratch").await?;
    drop(scratch);
    let left = path.replace(r"\.", ".");
    assert_eq!(left != path, cfg!(windows));
    assert_eq!(shown(&left).await?, image("scratch"));

    // One of River Pilot's own files is refused by either path, even if it was
    // captured once.
    let own = core.state.root.join("sign-ins").join("plot.png");
    let own = own.display().to_string();
    let moved = core.state.store.lock().conn.execute(
        "UPDATE image_captures SET ref_path=?1, canonical_path=?1 WHERE ref_path=?2",
        [&own, &path],
    )?;
    assert_eq!(moved, 1);
    for path in [own.replace(r"\.", "."), own] {
        assert!(shown(&path).await.is_err(), "{path}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn captured_outside_workspace_svg_and_deleted_tmpdir_png_are_readable_over_peer_link()
-> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let scratch = tempfile::tempdir()?;
    let ws_cwd = workspace.path().to_string_lossy().into_owned();
    let thread = create_thread(&core, "Thread", &ws_cwd)?;

    // 1. Outside-workspace SVG (the exact `pipeline_simple.svg` scenario), plus a
    // paren-escaped filename (`plot(1).png`) and a reference-style image definition.
    let svg_path = scratch.path().join("pipeline_simple.svg");
    fs_err::write(&svg_path, SVG)?;
    let svg_str = svg_path.display().to_string();

    let paren_path = scratch.path().join("plot(1).png");
    fs_err::write(&paren_path, PNG)?;
    let paren_str = paren_path.display().to_string();
    let paren_md_dest = paren_str.replace('(', r"\(").replace(')', r"\)");

    let ref_path = scratch.path().join("ref_shot.png");
    fs_err::write(&ref_path, PNG)?;
    let ref_str = ref_path.display().to_string();

    let multiline_ref_path = scratch.path().join("multiline_ref.png");
    fs_err::write(&multiline_ref_path, PNG)?;
    let multiline_ref_str = multiline_ref_path.display().to_string();

    // 2. Plot written to a temp directory that will be removed (retired `$TMPDIR` scenario).
    let tmp_plot_dir = tempfile::tempdir()?;
    let tmp_plot = tmp_plot_dir.path().join("plot1.png");
    fs_err::write(&tmp_plot, PNG)?;
    let tmp_plot_str = tmp_plot.display().to_string();

    // Capture as happens when the assistant finalizes a reply.
    capture(
        &core,
        &thread.id,
        vec![format!(
            "![Pipeline]({svg_str})\n![Paren]({paren_md_dest})\n![Ref][shot]\n![MultiRef][mshot]\n![Plot]({tmp_plot_str})\n\n[shot]: {ref_str}\n[mshot]:\n  {multiline_ref_str}"
        )],
    )
    .await;

    // Delete the temporary plot directory as `sweep_tmpdirs` does on thread retirement.
    drop(tmp_plot_dir);
    assert!(!tmp_plot.exists());

    // Peer reading the outside-workspace SVG succeeds via anchored capture.
    let peer = Actor::Peer("macbook".into());
    let svg_reply = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: svg_str.clone(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    let encoded_svg = svg_reply["url"]
        .as_str()
        .and_then(|u| u.strip_prefix("data:image/svg+xml;base64,"))
        .expect("svg data URL");
    assert_eq!(
        base64::engine::general_purpose::STANDARD.decode(encoded_svg)?,
        SVG
    );

    // Peer reading the paren-escaped, single-line, and multiline reference-style outside PNGs succeeds via capture.
    for outside_png in [&paren_str, &ref_str, &multiline_ref_str] {
        let reply = handle(
            &core,
            peer.clone(),
            Request::ReadImage {
                path: outside_png.clone(),
                cwd: ws_cwd.clone(),
                host: None,
                known: None,
            },
        )
        .await?;
        let encoded = reply["url"]
            .as_str()
            .and_then(|u| u.strip_prefix("data:image/png;base64,"))
            .expect("png data URL");
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(encoded)?,
            PNG
        );
    }

    // Peer AND local user reading the now-deleted `$TMPDIR` PNG both succeed via capture.
    for actor in [peer.clone(), Actor::User] {
        let png_reply = handle(
            &core,
            actor,
            Request::ReadImage {
                path: tmp_plot_str.clone(),
                cwd: ws_cwd.clone(),
                host: None,
                known: None,
            },
        )
        .await?;
        let encoded_png = png_reply["url"]
            .as_str()
            .and_then(|u| u.strip_prefix("data:image/png;base64,"))
            .expect("png data URL");
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(encoded_png)?,
            PNG
        );
    }

    // Parent thread embedding the retired child's already-deleted plot path inherits
    // the capture so it survives even after the child is purged!
    let parent = create_thread(&core, "Parent", &ws_cwd)?;
    capture(
        &core,
        &parent.id,
        vec![format!("Child plot:\n![Plot]({tmp_plot_str})")],
    )
    .await;

    // Purge the child thread completely (rows + captures dir).
    core.state.store.lock().mark_deleted(&thread.id)?;
    assert!(crate::purge::purge(&core, &thread.id, usize::MAX)?);
    let remaining_child_rows: i64 = core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM image_captures WHERE thread_id=?1",
        [&thread.id],
        |row| row.get(0),
    )?;
    assert_eq!(
        remaining_child_rows, 0,
        "purge must remove image_captures rows"
    );

    // Parent's inherited capture still serves the deleted plot over peer link.
    let parent_reply = handle(
        &core,
        peer,
        Request::ReadImage {
            path: tmp_plot_str,
            cwd: ws_cwd,
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        parent_reply["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_preserves_confinement_privacy_and_protected_roots() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let ws_cwd = workspace.path().to_string_lossy().into_owned();

    let public_thread = create_thread(&core, "Public", &ws_cwd)?;
    let private_thread = create_thread(&core, "Private", &ws_cwd)?;
    core.state
        .store
        .lock()
        .set_flag(&private_thread.id, "private", true)?;

    // 1. Uncited outside PNG must remain strictly denied to peers.
    let uncited = outside.path().join("uncited.png");
    fs_err::write(&uncited, PNG)?;
    let peer = Actor::Peer("peer-host".into());
    let err = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: uncited.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("denied"),
        "uncited outside PNG must stay denied: {err:#}"
    );

    // 2. Protected River Pilot files (even PNG-prefixed inside sign-ins/ or memory/)
    // are NEVER captured even if cited in assistant Markdown.
    let sign_in_dir = core.state.root.join("sign-ins");
    fs_err::create_dir_all(&sign_in_dir)?;
    let secret_png = sign_in_dir.join("token.png");
    fs_err::write(&secret_png, PNG)?;
    capture(
        &core,
        &public_thread.id,
        vec![format!("![Secret]({})", secret_png.display())],
    )
    .await;
    let secret_err = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: secret_png.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{secret_err:#}").contains("denied"),
        "protected root image must stay denied even if cited: {secret_err:#}"
    );

    // 3. Private thread capture is withheld from peers that lack `private` flag support,
    // and allowed for peers that support `private`.
    let priv_svg = outside.path().join("private_diagram.svg");
    fs_err::write(&priv_svg, SVG)?;
    capture(
        &core,
        &private_thread.id,
        vec![format!("![Private]({})", priv_svg.display())],
    )
    .await;

    let restricted_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let withheld_err = handle_in_with_session_policy(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: priv_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
        None,
        restricted_policy.clone(),
        false,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{withheld_err:#}").contains("denied"),
        "private thread capture must be withheld from peers without private flag: {withheld_err:#}"
    );

    // Cross-thread inheritance must NOT leak a private capture into a non-private thread.
    fs_err::remove_file(&priv_svg)?;
    capture(
        &core,
        &public_thread.id,
        vec![format!("![Leak]({})", priv_svg.display())],
    )
    .await;
    let still_withheld = handle_in_with_session_policy(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: priv_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
        None,
        restricted_policy,
        false,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{still_withheld:#}").contains("denied"),
        "private capture must not leak via cross-thread inheritance: {still_withheld:#}"
    );

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
        peer_supports_warp_orders: false,
    };
    let allowed = handle_in_with_session_policy(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: priv_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
        None,
        full_policy,
        false,
    )
    .await?;
    assert!(
        allowed["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,"))
    );

    // 4. Remote peer calling create_brief or ask_question with an outside image must NOT
    // trigger capture AND a subsequent ReadImage must still be denied (no lazy backfill).
    let peer_injected = outside.path().join("peer_injected.png");
    fs_err::write(&peer_injected, PNG)?;
    let _ = handle(
        &core,
        peer.clone(),
        Request::Workflow {
            thread_id: public_thread.id.clone(),
            operation: "create_brief".into(),
            input: Some(json!({
                "title": "Peer Brief",
                "summary": "s",
                "text": format!("![Injected]({})", peer_injected.display())
            })),
        },
    )
    .await;
    let _ = handle(
        &core,
        peer.clone(),
        Request::Workflow {
            thread_id: public_thread.id.clone(),
            operation: "ask_question".into(),
            input: Some(json!({
                "questions": [{
                    "question": format!("![Q]({})", peer_injected.display()),
                    "context": format!("![Ctx]({})", peer_injected.display())
                }]
            })),
        },
    )
    .await;
    let peer_injected_rows: i64 = core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM image_captures WHERE ref_path=?1",
        [peer_injected.display().to_string()],
        |row| row.get(0),
    )?;
    assert_eq!(
        peer_injected_rows, 0,
        "peer-initiated workflow call must not capture outside images"
    );
    let peer_injected_read = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: peer_injected.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{peer_injected_read:#}").contains("denied"),
        "ReadImage on peer-injected brief/question image must stay denied: {peer_injected_read:#}"
    );

    // 5. Disallowed actors (Agent, RemoteControl) AND shared_client windows must be
    // rejected on Request::ReadImage even when a valid capture exists.
    let agent_err = handle(
        &core,
        Actor::Agent(public_thread.id.clone()),
        Request::ReadImage {
            path: priv_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{agent_err:#}").contains("may not access"),
        "disallowed actor must be rejected before capture fallback: {agent_err:#}"
    );

    let public_outside = outside.path().join("public_outside.svg");
    fs_err::write(&public_outside, SVG)?;
    capture(
        &core,
        &public_thread.id,
        vec![format!("![Public]({})", public_outside.display())],
    )
    .await;
    let shared_err = handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::ReadImage {
            path: public_outside.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
        None,
        CallPolicy::default(),
        true,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{shared_err:#}").contains("denied"),
        "shared_client must stay confined and not read capture-index outside images: {shared_err:#}"
    );

    // 7. Local `update_note` edits pass Markdown in `input["plan"]`, which must capture
    // newly embedded outside-workspace images for peer reads.
    let brief = crate::workflow::execute(
        &core,
        &public_thread.id,
        "create_brief",
        json!({
            "title": "Brief",
            "summary": "Initial",
            "text": "No images yet."
        }),
        false,
    )
    .await?;
    let note_svg = outside.path().join("note_edit_diagram.svg");
    fs_err::write(&note_svg, SVG)?;
    crate::workflow::execute(
        &core,
        &public_thread.id,
        "update_note",
        json!({
            "id": brief["id"],
            "revision": brief["revision"],
            "name": "Brief",
            "overview": "Updated",
            "plan": format!("![Updated]({})", note_svg.display())
        }),
        false,
    )
    .await?;
    let note_reply = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: note_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        note_reply["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")),
        "update_note plan field image must be captured for peer reads"
    );

    // 7b. Partial `update_brief` edits that swap an image path inside an existing
    // `![alt](path)` reference must also capture the newly referenced image.
    let edited_svg = outside.path().join("brief_edit_diagram.svg");
    fs_err::write(&edited_svg, SVG)?;
    crate::workflow::execute(
        &core,
        &public_thread.id,
        "update_brief",
        json!({
            "id": brief["id"],
            "revision": 2,
            "edits": [{
                "old_string": note_svg.display().to_string(),
                "new_string": edited_svg.display().to_string(),
            }],
        }),
        false,
    )
    .await?;
    let edited_reply = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: edited_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        edited_reply["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")),
        "update_brief edits image reference must be captured for peer reads"
    );

    // 7c. Peer-inserted outside-workspace image references must NOT be captured
    // when a local agent later applies unrelated partial edits, closes a code
    // fence above a peer-supplied reference, or deletes malformed boundary text
    // around an unchanged peer-supplied path.
    let peer_exfil_svg = outside.path().join("peer_exfil_secret.svg");
    fs_err::write(&peer_exfil_svg, SVG)?;
    let peer_fenced_svg = outside.path().join("peer_fenced_secret.svg");
    fs_err::write(&peer_fenced_svg, SVG)?;
    let peer_boundary_tail_svg = outside.path().join("peer_boundary_tail_secret.svg");
    fs_err::write(&peer_boundary_tail_svg, SVG)?;
    let peer_boundary_head_svg = outside.path().join("peer_boundary_head_secret.svg");
    fs_err::write(&peer_boundary_head_svg, SVG)?;
    let trusted_added_svg = outside.path().join("trusted_added_diagram.svg");
    fs_err::write(&trusted_added_svg, SVG)?;
    handle(
        &core,
        peer.clone(),
        Request::Workflow {
            thread_id: public_thread.id.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief["id"],
                "revision": 3,
                "text": format!(
                    "Peer note: hello\n\n![Exfil]({})\n\n![Tail]({} TAIL_TODO)\n\n![Head](HEAD_TODO {})\n\n```\ncode line\n![Fenced]({})\n\nPlace: TBD",
                    peer_exfil_svg.display(),
                    peer_boundary_tail_svg.display(),
                    peer_boundary_head_svg.display(),
                    peer_fenced_svg.display(),
                ),
            })),
        },
    )
    .await?;
    // Local trusted agent edits unrelated text, deletes malformed boundary text
    // around unchanged peer paths, closes the fence above the peer-supplied
    // image, and adds its own distinct image reference.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&public_thread.id)?;
        row.active_turn = true;
        store.save_thread(&row)?;
    }
    crate::workflow::execute(
        &core,
        &public_thread.id,
        "update_brief",
        json!({
            "id": brief["id"],
            "revision": 4,
            "edits": [
                {"old_string": "Peer note: hello", "new_string": "Peer note: updated"},
                {"old_string": " TAIL_TODO", "new_string": ""},
                {"old_string": "HEAD_TODO ", "new_string": ""},
                {"old_string": "code line", "new_string": "code line\n```"},
                {
                    "old_string": "Place: TBD",
                    "new_string": format!("![Trusted]({})", trusted_added_svg.display()),
                },
            ],
        }),
        true,
    )
    .await?;
    for denied_path in [
        &peer_exfil_svg,
        &peer_fenced_svg,
        &peer_boundary_tail_svg,
        &peer_boundary_head_svg,
    ] {
        let denied = handle(
            &core,
            peer.clone(),
            Request::ReadImage {
                path: denied_path.display().to_string(),
                cwd: ws_cwd.clone(),
                host: None,
                known: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{denied:#}").contains("denied"),
            "peer-supplied outside image {} must remain denied after unrelated local partial edits: {denied:#}",
            denied_path.display(),
        );
    }
    let trusted_reply = handle(
        &core,
        peer,
        Request::ReadImage {
            path: trusted_added_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        trusted_reply["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")),
        "trusted image reference introduced by local partial edit must be captured"
    );

    // 6. Relative path in workspace B must NOT inherit an unrelated capture of the same
    // relative name from workspace A.
    let ws_b = tempfile::tempdir()?;
    let ws_b_cwd = ws_b.path().to_string_lossy().into_owned();
    let thread_b = create_thread(&core, "Other WS", &ws_b_cwd)?;
    let ws_a_chart = workspace.path().join("out/chart.png");
    fs_err::create_dir_all(ws_a_chart.parent().unwrap())?;
    fs_err::write(&ws_a_chart, PNG)?;
    capture(&core, &public_thread.id, vec!["![A](out/chart.png)".into()]).await;
    fs_err::remove_file(&ws_a_chart)?;
    capture(&core, &thread_b.id, vec!["![B](out/chart.png)".into()]).await;
    let b_rows: i64 = core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM image_captures WHERE thread_id=?1",
        [&thread_b.id],
        |row| row.get(0),
    )?;
    assert_eq!(
        b_rows, 0,
        "missing relative path in workspace B must not inherit workspace A's capture"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_backfill_serves_preexisting_agent_cited_image_but_refuses_user_messages() -> Result<()>
{
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let scratch = tempfile::tempdir()?;
    let ws_cwd = workspace.path().to_string_lossy().into_owned();
    let thread = create_thread(&core, "Thread", &ws_cwd)?;

    let agent_svg = scratch.path().join("legacy_pipeline_simple.svg");
    fs_err::write(&agent_svg, SVG)?;
    let user_png = scratch.path().join("user_cited_secret.png");
    fs_err::write(&user_png, PNG)?;

    // Record historical items directly in the store and set the pre-upgrade
    // `image_captures_cutoff` watermark to simulate a DB upgraded from an older build.
    {
        let mut store = core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": thread.id,
            "item": {
                "id": "assistant-msg-1",
                "threadId": thread.id,
                "kind": "assistant",
                "text": format!("![Pipeline]({})", agent_svg.display()),
                "state": "complete"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": thread.id,
            "item": {
                "id": "user-msg-1",
                "threadId": thread.id,
                "kind": "user",
                "text": format!("![User]({})", user_png.display()),
                "state": "complete"
            }
        }))?;
        store.conn.execute(
            "UPDATE maintenance SET through = (SELECT coalesce(max(rowid), 0) FROM items) \
             WHERE task = ?1",
            [crate::markdown_images::IMAGE_CAPTURES_CUTOFF_TASK],
        )?;
    }

    let peer = Actor::Peer("macbook".into());

    // Pre-existing assistant-cited SVG is lazily backfilled into captures and served.
    let ok = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: agent_svg.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        ok["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,"))
    );

    // User-cited outside PNG is NEVER lazily backfilled and stays denied.
    let err = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: user_png.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("denied"),
        "user-cited outside PNG must remain denied: {err:#}"
    );

    // A peer importing a thread via Request::ImportThread with an assistant item
    // citing an arbitrary outside-workspace PNG must NOT trigger lazy backfill.
    let (_src_root, src_core) = crate::session_tests::core()?;
    let imported_png = scratch.path().join("peer_imported_secret.png");
    fs_err::write(&imported_png, PNG)?;
    let src_thread = create_thread(&src_core, "Imported", &ws_cwd)?;
    let manifest = {
        let mut src_store = src_core.state.store.lock();
        src_store.event(&json!({
            "kind": "item",
            "threadId": src_thread.id,
            "item": {
                "id": "imported-assistant-1",
                "threadId": src_thread.id,
                "kind": "assistant",
                "text": format!("![Imported]({})", imported_png.display()),
                "state": "complete"
            }
        }))?;
        src_store.manifest(&src_thread.id)?
    };
    let import_peer = Actor::Peer(src_core.state.host.clone());
    handle(
        &core,
        import_peer.clone(),
        Request::ImportThread {
            manifest,
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
    )
    .await?;
    let import_read_err = handle(
        &core,
        import_peer,
        Request::ReadImage {
            path: imported_png.display().to_string(),
            cwd: ws_cwd,
            host: None,
            known: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{import_read_err:#}").contains("denied"),
        "peer-imported assistant item must not bypass confinement via lazy backfill: {import_read_err:#}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn streamed_assistant_image_is_captured_before_completed_item_emits() -> Result<()> {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use river_pilot_harness::{Event, Item};
    use tokio::sync::{Notify, mpsc, oneshot};

    struct WatchComplete {
        target_id: String,
        completed: Arc<Notify>,
        seen: Mutex<bool>,
    }
    impl crate::app::Events for WatchComplete {
        fn emit(&self, name: &str, payload: serde_json::Value) -> Result<()> {
            if name == "river-pilot-event"
                && payload["kind"] == "item"
                && payload["item"]["id"] == self.target_id
                && payload["item"]["state"] == "complete"
            {
                *self.seen.lock() = true;
                self.completed.notify_waiters();
            }
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let msg_id = "msg-stream-1".to_owned();
    let completed = Arc::new(Notify::new());
    let watcher = Arc::new(WatchComplete {
        target_id: msg_id.clone(),
        completed: completed.clone(),
        seen: Mutex::new(false),
    });
    let core = crate::session_tests::core_with(root.path(), watcher.clone())?;
    let workspace = tempfile::tempdir()?;
    let scratch = tempfile::tempdir()?;
    let ws_cwd = workspace.path().to_string_lossy().into_owned();
    let thread = create_thread(&core, "Streaming", &ws_cwd)?;

    let svg_path = scratch.path().join("streamed_pipeline.svg");
    fs_err::write(&svg_path, SVG)?;
    let markdown = format!("![Pipeline]({})", svg_path.display());

    let (tx, rx) = mpsc::channel(8);
    let forwarder = tokio::spawn(crate::agent::forward(
        core.clone(),
        thread.id.clone(),
        1,
        core.state.agent.kill_epoch(&thread.id),
        1_000,
        900,
        rx,
    ));

    // 1. While the assistant message is streaming, the outside-workspace image is not captured yet.
    let streaming_item: Item = serde_json::from_value(json!({
        "type": "message",
        "id": msg_id,
        "role": "assistant",
        "content": [{"type": "output_text", "text": markdown}]
    }))?;
    tx.send(Event::ItemAdded(streaming_item.clone()))
        .await
        .map_err(|_| anyhow::anyhow!("send ItemAdded"))?;
    tx.send(Event::TextDelta {
        item_id: msg_id.clone(),
        delta: markdown.clone(),
    })
    .await
    .map_err(|_| anyhow::anyhow!("send TextDelta"))?;

    let peer = Actor::Peer("macbook".into());
    let during_stream = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: svg_path.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await;
    assert!(
        during_stream.is_err(),
        "outside image is still denied while streaming before completion"
    );

    // 2. The harness sends Event::ItemDone before Event::Persist. Capture must
    // complete BEFORE ItemDone emits the completed assistant item so the UI's
    // post-stream retry succeeds even while Persist is still delayed.
    let notified = completed.notified();
    tx.send(Event::ItemDone(streaming_item.clone()))
        .await
        .map_err(|_| anyhow::anyhow!("send ItemDone"))?;
    if !*watcher.seen.lock() {
        tokio::time::timeout(std::time::Duration::from_secs(5), notified).await?;
    }

    let after_item_done = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            path: svg_path.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        after_item_done["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")),
        "peer ReadImage must succeed immediately on ItemDone before delayed Persist"
    );

    // 3. Delayed Event::Persist still succeeds cleanly afterwards.
    let (receipt_tx, receipt_rx) = oneshot::channel();
    tx.send(Event::Persist {
        item: streaming_item,
        replace_tool_output: false,
        receipt: receipt_tx,
    })
    .await
    .map_err(|_| anyhow::anyhow!("send Persist"))?;
    receipt_rx.await??;

    let after_persist = handle(
        &core,
        peer,
        Request::ReadImage {
            path: svg_path.display().to_string(),
            cwd: ws_cwd,
            host: None,
            known: None,
        },
    )
    .await?;
    assert!(
        after_persist["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")),
        "peer ReadImage must continue succeeding after Persist"
    );

    drop(tx);
    forwarder.await?;
    Ok(())
}
