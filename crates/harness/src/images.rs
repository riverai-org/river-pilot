//! Keeps a Responses or Chat Completions request's images within the shared
//! dimension and byte limits (`2000 px`, `5 MB`).

use std::io::Cursor;

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::ImageReader;
use serde_json::{Value, json};
use tracing::warn;

use crate::messages::{IMAGE_MAX_BYTES, IMAGE_MAX_DIMENSION, resize_image_bytes};

/// `body`, a Responses or Chat Completions request, with each image exceeding
/// the shared `MessagesClient`/`InteractionsClient` limits (`2000 px`, `5 MB`)
/// scaled down and compressed. An image stays in its thread's history, so one
/// too large would otherwise bloat or fail every later request. Every other
/// image is sent as it is.
pub(crate) async fn fit(mut body: Value) -> Result<Value> {
    if parts(&mut body).all(|part| url(part).is_none()) {
        return Ok(body);
    }
    // Decoding a large picture takes long enough to hold up other threads' work.
    tokio::task::spawn_blocking(move || {
        parts(&mut body).for_each(fit_part);
        body
    })
    .await
    .context("scaling a request's images")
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

fn fit_part(part: &mut Value) {
    let Some(url) = url(part) else { return };
    let Some((_, data)) = url.as_str().and_then(|url| url.split_once(";base64,")) else {
        return;
    };
    let Ok(bytes) = STANDARD.decode(data) else {
        return;
    };
    if !bytes_too_large(&bytes) {
        return;
    }
    match resize_image_bytes(&bytes) {
        Ok((media_type, Some(data))) => *url = json!(format!("data:{media_type};base64,{data}")),
        Ok((_, None)) => {}
        Err(error) => {
            warn!(
                error = format!("{error:#}"),
                "an image in the request is too large to send; replacing it with a note"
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
        }
    }
}

/// Whether the image exceeds the shared dimension or byte limits (`2000 px`,
/// `5 MB`). An image within the byte limit whose dimensions cannot be read is
/// left for the API to judge.
fn bytes_too_large(bytes: &[u8]) -> bool {
    if bytes.len() > IMAGE_MAX_BYTES {
        return true;
    }
    let Some((width, height)) = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
    else {
        return false;
    };
    width > IMAGE_MAX_DIMENSION || height > IMAGE_MAX_DIMENSION
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{Json, Router, extract::State, routing::post};
    use parking_lot::Mutex;
    use tokio::sync::mpsc;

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

    /// Sends a message with `images` through each client, and returns the
    /// image URLs each one put on the wire.
    async fn sent(images: &[String]) -> [Vec<String>; 2] {
        async fn keep(State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>) {
            seen.lock().push(body);
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/v1/responses", post(keep))
            .route("/v1/chat/completions", post(keep))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("key".into()),
        };
        let mut message = Item::user_text("Compare these");
        let Item::Message(inner) = &mut message else {
            unreachable!()
        };
        inner
            .content
            .extend(images.iter().map(|image_url| Content::InputImage {
                image_url: image_url.clone(),
            }));
        let request = Request {
            input: vec![message],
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
        let mut urls = Vec::new();
        for client in clients {
            let (sink, _events) = mpsc::channel(64);
            // The server answers with no stream: only what it was sent matters.
            let _ = client.stream(&request, sink).await;
            let mut body = seen.lock().remove(0);
            seen.lock().clear();
            urls.push(
                parts(&mut body)
                    .filter_map(|part| Some(url(part)?.as_str().unwrap().to_owned()))
                    .collect(),
            );
        }
        urls.try_into().unwrap()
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

    #[tokio::test]
    async fn an_image_whose_size_cannot_be_read_is_left_to_the_api() {
        let odd = ["data:image/heic;base64,AAAA", "https://example.com/a.png"].map(String::from);
        for urls in sent(&odd).await {
            assert_eq!(urls, odd);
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
            let mut body = fit(body).await.unwrap();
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
        let fitted = fit(responses_body).await.unwrap();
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
        let chat_fitted = fit(single_chat).await.unwrap();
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
            STANDARD.encode(vec![0x5a_u8; IMAGE_MAX_BYTES + 1])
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
        let fitted = fit(body).await.unwrap();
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
