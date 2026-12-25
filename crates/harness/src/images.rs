//! Images on their way to a model. Every image a request carries is decoded
//! in full first (`messages::resize_image_bytes`), scaled down and compressed
//! past the shared limits (`2000 px`, `5 MB`), and replaced by a note when it
//! cannot be read. A server refuses a whole request over one image it cannot
//! read, and an image stays in its thread's history, so one bad image would
//! otherwise fail every later request of the thread.

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    sync::{Arc, LazyLock},
};

use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tracing::warn;

use crate::messages::resize_image_base64;

/// What `resize_image_base64` made of an image: its media type and any new
/// data, or why it cannot be sent.
type Checked = Result<(&'static str, Option<Arc<str>>), Arc<str>>;

/// Checked images by a hash of their data, so an image in a thread's history
/// is decoded once rather than on every request. The hash's keys are random
/// per process, so no image can be made to collide with another. Emptied
/// when full.
#[derive(Default)]
struct Cache {
    entries: HashMap<u64, Checked>,
    bytes: usize,
}

const CACHE_ENTRIES: usize = 4_096;
const CACHE_BYTES: usize = 64 << 20;

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);
static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// The image with base64 `data` as the cache and `image_key` name it.
pub(crate) fn key(data: &str) -> u64 {
    KEYS.hash_one(data)
}

/// The image at `image_url` as `StreamEvent::ImagesLeftOut` names it.
pub(crate) fn image_key(image_url: &str) -> u64 {
    match image_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
    {
        Some((_, data)) => key(data),
        None => key(image_url),
    }
}

/// `resize_image_base64` for the base64 `data` of an image, remembered.
pub(crate) fn checked(data: &str) -> Result<(&'static str, Option<Arc<str>>)> {
    let key = KEYS.hash_one(data);
    let found = CACHE.lock().entries.get(&key).cloned();
    let checked = found.unwrap_or_else(|| {
        let checked: Checked = match resize_image_base64(data) {
            Ok((media_type, resized)) => Ok((media_type, resized.map(Arc::from))),
            Err(error) => Err(Arc::from(format!("{error:#}"))),
        };
        let size = match &checked {
            Ok((_, Some(text))) | Err(text) => text.len(),
            Ok((_, None)) => 0,
        };
        let mut cache = CACHE.lock();
        if cache.entries.len() >= CACHE_ENTRIES || cache.bytes + size > CACHE_BYTES {
            *cache = Cache::default();
        }
        if !cache.entries.contains_key(&key) {
            cache.bytes += size;
            cache.entries.insert(key, checked.clone());
        }
        checked
    });
    checked.map_err(|error| anyhow!("{error}"))
}

/// `body`, a Responses or Chat Completions request, with each image checked
/// as the module says, and the images it carries as notes (`image_key`). The
/// thread's history is not changed: an image already in it is checked again
/// on each request, from the cache.
pub(crate) async fn fit(mut body: Value) -> Result<(Value, Vec<u64>)> {
    if parts(&mut body).all(|part| url(part).is_none()) {
        return Ok((body, Vec::new()));
    }
    // Decoding a large picture takes long enough to hold up other threads' work.
    tokio::task::spawn_blocking(move || {
        let left_out = parts(&mut body).filter_map(fit_part).collect();
        (body, left_out)
    })
    .await
    .context("checking a request's images")
}

fn parts(body: &mut Value) -> impl Iterator<Item = &mut Value> {
    let list = if body.get("input").is_some() {
        "input"
    } else {
        "messages"
    };
    body.get_mut(list)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|message| message.get_mut("content")?.as_array_mut())
        .flatten()
}

/// The image's URL: the value itself in a Responses part, inside an object in
/// a Chat Completions one.
fn url(part: &mut Value) -> Option<&mut Value> {
    match part["type"].as_str()? {
        "input_image" => part.get_mut("image_url"),
        "image_url" => part.get_mut("image_url")?.get_mut("url"),
        _ => None,
    }
}

/// Checks one part, and returns the key of an image it replaced by a note.
fn fit_part(part: &mut Value) -> Option<u64> {
    let url = url(part)?;
    // River Pilot makes every image a data URL. A web address, from history
    // made elsewhere, goes as it is: only a server that fetches it can read it.
    let text = url.as_str().unwrap_or_default();
    if text.starts_with("https://") || text.starts_with("http://") {
        return None;
    }
    let fitted = text
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .context("the image is not a base64 data URL")
        .and_then(|(label, data)| Ok((label, data, checked(data)?)))
        .map(|(label, data, checked)| match checked {
            (media_type, Some(data)) => Some(format!("data:{media_type};base64,{data}")),
            (media_type, None) if media_type != label => {
                Some(format!("data:{media_type};base64,{data}"))
            }
            (_, None) => None,
        });
    match fitted {
        Ok(Some(fitted)) => {
            *url = json!(fitted);
            None
        }
        Ok(None) => None,
        Err(error) => {
            let key = image_key(text);
            warn!(
                error = format!("{error:#}"),
                "an image in the request cannot be sent; replacing it with a note"
            );
            let kind = if part["type"] == "input_image" {
                "input_text"
            } else {
                "text"
            };
            *part = json!({
                "type": kind,
                "text": format!("[An image was here, but it could not be sent: {error:#}]"),
            });
            Some(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, sync::Arc};

    use axum::{Json, Router, extract::State, routing::post};
    use parking_lot::Mutex;
    use tokio::sync::mpsc;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use image::ImageReader;

    use super::*;
    use crate::{
        chat::ChatClient,
        item::{Content, Item},
        responses::{
            AuthScheme, Credential, Endpoint, HttpClient, Request, ResponsesClient, RetryPolicy,
        },
    };

    fn data_url(width: u32, height: u32) -> String {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        format!(
            "data:image/png;base64,{}",
            STANDARD.encode(bytes.into_inner())
        )
    }

    fn dimensions(url: &str) -> (u32, u32) {
        let (_, data) = url.split_once(";base64,").unwrap();
        ImageReader::new(Cursor::new(STANDARD.decode(data).unwrap()))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap()
    }

    /// Sends `input` through each client to a stand-in provider, and returns
    /// the body each one put on the wire.
    async fn sent_bodies(input: Vec<Item>) -> [Value; 2] {
        sent_reporting(input).await.map(|(body, _)| body)
    }

    /// `sent_bodies`, with each `StreamEvent::ImagesLeftOut` each client sent.
    async fn sent_reporting(input: Vec<Item>) -> [(Value, Vec<Vec<u64>>); 2] {
        async fn keep(State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>) {
            seen.lock().push(body);
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/v1/responses", post(keep))
            .route("/v1/chat/completions", post(keep))
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("key".into()),
        };
        let request = Request {
            input,
            ..Request::preview("gpt-test", "", String::new())
        };
        let retry = RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        };
        let clients: [Box<dyn ResponsesClient>; 2] = [
            Box::new(HttpClient::new(endpoint.clone(), retry.clone()).unwrap()),
            Box::new(ChatClient::new(endpoint, retry).unwrap()),
        ];
        let mut sent = Vec::new();
        for client in clients {
            let (sink, mut events) = mpsc::channel(64);
            // The server answers with no stream: only what it was sent matters.
            let _ = client.stream(&request, sink).await;
            let mut left_out = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let crate::responses::StreamEvent::ImagesLeftOut(keys) = event {
                    left_out.push(keys);
                }
            }
            sent.push((seen.lock().remove(0), left_out));
            seen.lock().clear();
        }
        sent.try_into().unwrap()
    }

    /// Sends a message with `images` through each client, and returns the
    /// image URLs each one put on the wire.
    async fn sent(images: &[String]) -> [Vec<String>; 2] {
        let mut content = vec![Content::input_text("Compare these")];
        content.extend(images.iter().map(|image_url| Content::InputImage {
            image_url: image_url.clone(),
        }));
        sent_bodies(vec![Item::user(content)])
            .await
            .map(|mut body| {
                parts(&mut body)
                    .filter_map(|part| Some(url(part)?.as_str()?.to_owned()))
                    .collect()
            })
    }

    #[tokio::test]
    async fn images_past_dimension_or_byte_limits_are_scaled_down_on_the_wire() {
        // 2000x2000 within 5 MB is the limit itself; 2001 wide is scaled down.
        let (largest, past) = (data_url(2000, 2000), data_url(2001, 1000));
        for urls in sent(&[largest.clone(), past.clone()]).await {
            assert_eq!(urls.len(), 2);
            assert!(urls[0] == largest, "an image within the limit changed");
            assert_eq!(dimensions(&urls[1]), (2000, 1000));
            assert!(urls[1].starts_with("data:image/jpeg;base64,"));
        }
    }

    /// Whether a strict model server takes the image at `url`: a base64 data
    /// URI, a format it decodes, the whole image decoded within the `image`
    /// crate's default allocation limit, at most 16,384 pixels a side and
    /// one side at most 200 times the other (Hugging Face's `smart_resize`).
    fn engine_takes(url: &str) -> bool {
        let Some((_, data)) = url
            .strip_prefix("data:")
            .and_then(|rest| rest.split_once(";base64,"))
        else {
            return false;
        };
        let Some(image) = STANDARD
            .decode(data)
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
        else {
            return false;
        };
        let (short, long) = (
            image.width().min(image.height()),
            image.width().max(image.height()),
        );
        short > 0 && long <= 16_384 && long <= 200 * short
    }

    fn encoded_url(image: &image::DynamicImage, format: image::ImageFormat) -> String {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        format!(
            "data:{};base64,{}",
            format.to_mime_type(),
            STANDARD.encode(bytes.into_inner())
        )
    }

    /// A PNG whose header is whole and whose pixels are cut off, as a file
    /// still being written is.
    fn truncated_png() -> String {
        let picture = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([x as u8, y as u8, 7]));
        let url = encoded_url(&picture.into(), image::ImageFormat::Png);
        let (head, data) = url.split_at("data:image/png;base64,".len());
        format!("{head}{}", &data[..data.len() / 8 * 4])
    }

    fn svg() -> String {
        format!(
            "data:image/svg+xml;base64,{}",
            STANDARD.encode(r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"/>"#)
        )
    }

    /// Within the size limits, but far longer than it is wide.
    fn sliver() -> String {
        data_url(2000, 9)
    }

    #[tokio::test]
    async fn an_image_the_engine_cannot_take_becomes_a_note() {
        let odd = [
            truncated_png(),
            svg(),
            "data:image/heic;base64,AAAA".into(),
            "data:image/svg+xml,<svg/>".into(),
        ];
        let mut content = vec![Content::input_text("Compare these")];
        content.extend(odd.iter().map(|image_url| Content::InputImage {
            image_url: image_url.clone(),
        }));
        for mut body in sent_bodies(vec![Item::user(content)]).await {
            assert_eq!(parts(&mut body).filter_map(url).count(), 0, "{body}");
            let notes = body.to_string().matches("could not be sent").count();
            assert_eq!(notes, odd.len(), "{body}");
        }
    }

    /// Each client reports exactly the images it carries as notes, a data URL
    /// that is not base64 among them, and none it sends.
    #[tokio::test]
    async fn the_clients_report_the_images_they_leave_out() {
        let left_out = [
            truncated_png(),
            svg(),
            "data:image/heic;base64,AAAA".to_owned(),
            "data:image/svg+xml,<svg/>".to_owned(),
        ];
        let sent = [
            data_url(30, 20),
            sliver(),
            "https://example.com/a.png".to_owned(),
        ];
        let mut content = vec![Content::input_text("Compare these")];
        for image_url in sent.iter().chain(&left_out) {
            content.push(Content::InputImage {
                image_url: image_url.clone(),
            });
        }
        // One report per request: the coordinator keeps only the latest.
        let expected = vec![
            left_out
                .iter()
                .map(|url| image_key(url))
                .collect::<Vec<_>>(),
        ];
        for (body, reported) in sent_reporting(vec![Item::user(content)]).await {
            assert_eq!(reported, expected, "{body}");
        }
        // A request with nothing left out sends no report.
        for (_, reported) in sent_reporting(vec![Item::user(vec![Content::InputImage {
            image_url: data_url(30, 20),
        }])])
        .await
        {
            assert!(reported.is_empty());
        }
    }

    /// River Pilot makes no web address images; one from elsewhere is left
    /// to a server that can fetch it.
    #[tokio::test]
    async fn an_image_web_address_goes_as_it_is() {
        let remote = ["https://example.com/a.png".to_owned()];
        for urls in sent(&remote).await {
            assert_eq!(urls, remote);
        }
    }

    /// Anthropic and OpenAI take it; the engine takes it padded with white.
    #[tokio::test]
    async fn a_sliver_goes_padded_to_a_shape_the_engine_takes() {
        assert!(!engine_takes(&sliver()));
        for urls in sent(&[sliver()]).await {
            let [url] = urls.try_into().unwrap();
            assert!(engine_takes(&url));
            assert_eq!(dimensions(&url), (2000, 10));
        }
    }

    #[tokio::test]
    async fn an_oversized_image_goes_scaled_down_where_the_engine_takes_it() {
        let wide = data_url(17_000, 170);
        assert!(!engine_takes(&wide));
        for urls in sent(std::slice::from_ref(&wide)).await {
            let [url] = urls.try_into().unwrap();
            assert!(engine_takes(&url));
            assert_eq!(dimensions(&url), (2000, 20));
        }
    }

    /// A thread whose history already holds images the engine refuses goes
    /// on: each later request sends notes in their place, and the rest.
    #[tokio::test]
    async fn bad_images_already_in_history_do_not_stop_the_thread() {
        let good = data_url(30, 20);
        let mut history = Vec::new();
        let heic = "data:image/heic;base64,AAAA".to_owned();
        for url in [truncated_png(), svg(), heic] {
            history.push(Item::user(vec![
                Content::input_text("Look"),
                Content::InputImage { image_url: url },
            ]));
            let mut reply = Item::user(vec![Content::output_text("I cannot see it")]);
            if let Item::Message(message) = &mut reply {
                message.role = crate::item::Role::Assistant;
            }
            history.push(reply);
        }
        history.push(Item::user(vec![
            Content::input_text("And this one"),
            Content::InputImage {
                image_url: good.clone(),
            },
        ]));
        for mut body in sent_bodies(history).await {
            let urls: Vec<String> = parts(&mut body)
                .filter_map(|part| Some(url(part)?.as_str()?.to_owned()))
                .collect();
            assert_eq!(urls, std::slice::from_ref(&good));
            let notes = body.to_string().matches("could not be sent").count();
            assert_eq!(notes, 3, "{body}");
        }
    }

    #[tokio::test]
    async fn images_within_the_limits_go_unchanged_and_bmp_and_tiff_as_png() {
        let picture: image::DynamicImage = image::RgbImage::from_fn(1200, 800, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 239) as u8])
        })
        .into();
        let small = picture.resize(120, 80, image::imageops::FilterType::Triangle);
        let kept = [
            encoded_url(&picture, image::ImageFormat::Png),
            encoded_url(&picture, image::ImageFormat::Jpeg),
            encoded_url(&picture, image::ImageFormat::WebP),
            encoded_url(&small, image::ImageFormat::Gif),
        ];
        let converted = [image::ImageFormat::Bmp, image::ImageFormat::Tiff]
            .map(|format| encoded_url(&small, format));
        let images = [kept.as_slice(), converted.as_slice()].concat();
        for urls in sent(&images).await {
            assert_eq!(urls[..4], kept);
            for url in &urls[4..] {
                assert!(url.starts_with("data:image/png;base64,"), "{url:.40}");
                assert_eq!(dimensions(url), (120, 80));
            }
            assert!(urls.iter().all(|url| engine_takes(url)));
        }
    }

    #[tokio::test]
    async fn an_image_that_cannot_be_scaled_down_becomes_a_note() {
        // Only the header is whole, so the size reads and the pixels do not.
        let url = data_url(8000, 3841);
        let cut = url[.."data:image/png;base64,".len() + 64].to_owned();
        for (body, kind) in [
            (
                json!({"input": [{"content": [{"type": "input_image", "image_url": cut}]}]}),
                "input_text",
            ),
            (
                json!({"messages": [{"content": [{"type": "image_url", "image_url": {"url": cut}}]}]}),
                "text",
            ),
        ] {
            let mut body = fit(body).await.unwrap().0;
            let part = parts(&mut body).next().unwrap();
            assert_eq!(part["type"], kind);
            assert!(
                part["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("[An image was here")
            );
        }
    }

    /// Generates an opaque PNG of `(width, height)` with pseudo-random pixels
    /// so PNG compression cannot collapse it to a few kilobytes.
    fn noisy_png_url(width: u32, height: u32) -> String {
        let mut pixels = vec![0_u8; (width * height * 3) as usize];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for chunk in pixels.chunks_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let bytes = state.to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        let image = image::RgbImage::from_raw(width, height, pixels).unwrap();
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        format!(
            "data:image/png;base64,{}",
            STANDARD.encode(bytes.into_inner())
        )
    }

    #[tokio::test]
    async fn image_heavy_history_stays_under_serving_cap_after_fit() {
        const SERVING_CAP_BYTES: usize = 50 * 1024 * 1024;
        // A 1800x1800 noisy PNG (~9.7 MB raw, ~13 MB base64) is well under
        // OpenAI's 30,000-patch limit, so repeating 5 of them creates a >64 MiB
        // request body unless `fit` enforces the shared 5 MB image cap.
        let big = noisy_png_url(1800, 1800);
        let raw_len = STANDARD
            .decode(big.split_once(";base64,").unwrap().1)
            .unwrap()
            .len();
        assert!(
            raw_len > 5_000_000,
            "fixture image must exceed the 5 MB limit (got {raw_len} bytes)"
        );
        let responses_body = json!({
            "input": (0..5)
                .map(|index| json!({
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": format!("Screenshot {index}")},
                        {"type": "input_image", "image_url": big}
                    ]
                }))
                .collect::<Vec<_>>()
        });
        // Test the full >50 MiB history on Responses and verify Chat uses the
        // same 5 MB byte-cap re-encoding path.
        let before = serde_json::to_vec(&responses_body).unwrap().len();
        assert!(
            before > SERVING_CAP_BYTES,
            "fixture body must exceed 50 MiB before fit (got {before} bytes)"
        );
        let fitted = fit(responses_body).await.unwrap().0;
        let after = serde_json::to_vec(&fitted).unwrap().len();
        assert!(
            after < SERVING_CAP_BYTES,
            "fitted body must stay under 50 MiB (got {after} bytes, was {before})"
        );
        let single_chat = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "Screenshot"},
                    {"type": "image_url", "image_url": {"url": big}}
                ]
            }]
        });
        let chat_before = serde_json::to_vec(&single_chat).unwrap().len();
        let chat_fitted = fit(single_chat).await.unwrap().0;
        let chat_after = serde_json::to_vec(&chat_fitted).unwrap().len();
        assert!(
            chat_after < chat_before / 2,
            "chat image over 5 MB must be compressed (was {chat_before}, got {chat_after})"
        );
    }

    #[tokio::test]
    async fn transparent_oversized_png_keeps_png_alpha_and_unreadable_oversized_becomes_note() {
        // An oversized transparent PNG must remain PNG with alpha preserved.
        let mut rgba = image::RgbaImage::from_pixel(2001, 64, image::Rgba([10, 20, 30, 128]));
        rgba.put_pixel(0, 0, image::Rgba([255, 0, 0, 0]));
        let mut png_bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .unwrap();
        let alpha_url = format!(
            "data:image/png;base64,{}",
            STANDARD.encode(png_bytes.into_inner())
        );

        // An unreadable image payload above the 5 MB cap must become a note.
        let junk_url = format!(
            "data:image/heic;base64,{}",
            STANDARD.encode(vec![0x5a_u8; crate::messages::IMAGE_MAX_BYTES + 1])
        );

        let body = json!({
            "input": [{
                "type": "message",
                "role": "user",
                "content": [
                    {"type": "input_image", "image_url": alpha_url},
                    {"type": "input_image", "image_url": junk_url}
                ]
            }]
        });
        let fitted = fit(body).await.unwrap().0;
        let content = fitted["input"][0]["content"].as_array().unwrap();
        let fitted_alpha = content[0]["image_url"].as_str().unwrap();
        assert!(
            fitted_alpha.starts_with("data:image/png;base64,"),
            "transparent PNG must stay PNG: {fitted_alpha}"
        );
        assert_eq!(dimensions(fitted_alpha), (2000, 64));
        assert_eq!(content[1]["type"], "input_text");
        assert!(
            content[1]["text"]
                .as_str()
                .unwrap()
                .starts_with("[An image was here"),
            "oversized unreadable image must become a note: {}",
            content[1]
        );
    }
}
