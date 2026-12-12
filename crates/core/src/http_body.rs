//! Bounded HTTP response body reading shared across outbound HTTP clients.

/// Failure while reading a bounded HTTP response body with [`read_capped`].
#[derive(Debug)]
pub(crate) enum ReadCappedError {
    TooLarge,
    Timeout,
    Transport(reqwest::Error),
}

/// Reads an HTTP response body up to `max_bytes`, failing upfront on an
/// oversized `Content-Length` header and before buffering any chunk that would
/// exceed the cap.
pub(crate) async fn read_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> std::result::Result<Vec<u8>, ReadCappedError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(ReadCappedError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        if error.is_timeout() {
            ReadCappedError::Timeout
        } else {
            ReadCappedError::Transport(error)
        }
    })? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ReadCappedError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
