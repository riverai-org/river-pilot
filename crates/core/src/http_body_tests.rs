use anyhow::Result;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use crate::http_body::{ReadCappedError, read_capped};

async fn serve_once(raw_response: Vec<u8>) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req).await;
            let _ = stream.write_all(&raw_response).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok(format!("http://127.0.0.1:{port}"))
}

#[tokio::test]
async fn content_length_exceeding_cap_fails_upfront_with_too_large() -> Result<()> {
    let cap = 64usize;
    // Server declares Content-Length = cap + 1, sends only 2 bytes, then closes.
    // Without the upfront content_length() check, reading the truncated stream
    // would fail with Transport (UnexpectedEof) instead of TooLarge!
    let raw = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\nhi",
        cap + 1
    );
    let url = serve_once(raw.into_bytes()).await?;
    let client = rustls_provider::http_client().build()?;
    let resp = client.get(&url).send().await?;
    let err = read_capped(resp, cap)
        .await
        .expect_err("oversized Content-Length must fail upfront");
    assert!(
        matches!(err, ReadCappedError::TooLarge),
        "expected ReadCappedError::TooLarge, got {err:?}"
    );
    Ok(())
}

#[tokio::test]
async fn chunked_body_at_cap_succeeds_and_one_byte_over_fails_with_too_large() -> Result<()> {
    let cap = 64usize;
    let client = rustls_provider::http_client().build()?;

    let exact_body = "a".repeat(cap);
    let exact_raw = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        exact_body.len(),
        exact_body
    );
    let url = serve_once(exact_raw.into_bytes()).await?;
    let bytes = read_capped(client.get(&url).send().await?, cap)
        .await
        .expect("exact cap chunked body must succeed");
    assert_eq!(bytes.len(), cap);

    let over_body = "b".repeat(cap + 1);
    let over_raw = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        over_body.len(),
        over_body
    );
    let url = serve_once(over_raw.into_bytes()).await?;
    let err = read_capped(client.get(&url).send().await?, cap)
        .await
        .expect_err("chunked body 1 byte over cap must fail");
    assert!(
        matches!(err, ReadCappedError::TooLarge),
        "expected ReadCappedError::TooLarge, got {err:?}"
    );
    Ok(())
}
