use std::sync::Arc;

use anyhow::{Context, Result, bail};
use river_pilot_harness::{Item, ResponsesClient, responses::Request};
use serde_json::json;
use tokio::sync::mpsc;
use tracing::debug;

use crate::app::Core;

const INSTRUCTIONS: &str = "Name this coding thread. Reply with only the title: two to five words, specific to the task or question, no quotes, no trailing punctuation.";
const PROMPT_LIMIT: usize = 4000;

/// Asks the thread's model for a short title and applies it unless the user has
/// named the thread in the meantime. Failures leave the first-words title.
pub fn spawn(core: Core, thread_id: String, prompt: String) {
    spawn_named(core, thread_id, prompt, None);
}

/// A provisional title the generated one may replace, and the suffix it keeps.
pub struct Provisional {
    pub title: String,
    pub suffix: String,
}

/// Like `spawn`, for a thread that already carries `provisional.title`: the
/// generated title, followed by `provisional.suffix`, replaces it unless the
/// thread was renamed in the meantime.
pub fn spawn_named(
    core: Core,
    thread_id: String,
    prompt: String,
    provisional: Option<Provisional>,
) {
    core.runtime().spawn(async move {
        match generate(&core, &thread_id, &prompt).await {
            Ok(title) => {
                let state = &core.state;
                let mut store = state.store.lock();
                let Ok(thread) = store.thread(&thread_id) else {
                    return;
                };
                let title = match &provisional {
                    Some(provisional) if thread.title == provisional.title => {
                        format!("{title}{}", provisional.suffix)
                    }
                    _ if thread.untitled => title,
                    _ => return,
                };
                match store.patch(json!({"id": thread_id, "title": title, "untitled": false})) {
                    Ok(named) => match crate::warps::thread_event(&store, &named) {
                        Ok(event) => {
                            let _ = core.emit("river-pilot-event", event);
                        }
                        Err(error) => debug!(%error, "publishing generated title"),
                    },
                    Err(error) => debug!(%error, "applying generated title"),
                }
            }
            Err(error) => debug!(%error, "generating thread title"),
        }
    });
}

async fn generate(core: &Core, thread_id: &str, prompt: &str) -> Result<String> {
    let client = crate::providers::RoutedClient::new(core.clone())
        .with_thread(thread_id.to_owned())
        .background();
    generate_with_client(core, thread_id, prompt, Arc::new(client)).await
}

#[cfg(test)]
pub(crate) async fn generate_in(
    core: &Core,
    thread_id: &str,
    prompt: &str,
    presets: Vec<crate::provider::Preset>,
) -> Result<String> {
    let client = crate::providers::RoutedClient::new(core.clone())
        .with_thread(thread_id.to_owned())
        .with_presets(presets)
        .background();
    generate_with_client(core, thread_id, prompt, Arc::new(client)).await
}

async fn generate_with_client(
    core: &Core,
    thread_id: &str,
    prompt: &str,
    client: Arc<dyn ResponsesClient>,
) -> Result<String> {
    let model = {
        let state = &core.state;
        let thread = state.store.lock().thread(thread_id)?;
        let config = state.config.lock().clone();
        if thread.model.is_empty() {
            config.default_model.clone()
        } else {
            thread.model
        }
    };
    let mut cut = prompt.len().min(PROMPT_LIMIT);
    while cut > 0 && !prompt.is_char_boundary(cut) {
        cut -= 1;
    }
    let request = Request {
        model,
        instructions: INSTRUCTIONS.to_owned(),
        input: vec![Item::user_text(&prompt[..cut])],
        tools: Vec::new(),
        effort: Some("low".to_owned()),
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (sink, mut drain) = mpsc::channel(64);
    let (completion, ()) = tokio::join!(client.stream(&request, sink), async {
        while drain.recv().await.is_some() {}
    });
    let completion = completion?;
    let title = completion
        .items
        .iter()
        .filter_map(Item::assistant_text)
        .collect::<Vec<_>>()
        .join(" ");
    let title = clean(&title).context("empty title")?;
    if title.split_whitespace().count() > 8 {
        bail!("title too long: {title}");
    }
    Ok(title)
}

fn clean(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let title = line
        .trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | '*' | '#' | '.' | ':' | ',' | '!' | ' '
            )
        })
        .trim();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn cleans_model_output_into_a_title() {
        assert_eq!(
            clean("\"Operator max GPUs\".").as_deref(),
            Some("Operator max GPUs")
        );
        assert_eq!(
            clean("\n\n**Pool autoscaling thresholds**\n").as_deref(),
            Some("Pool autoscaling thresholds")
        );
        assert_eq!(clean("   "), None);
    }
}
