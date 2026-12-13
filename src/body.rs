//! Bound bytes as they arrive, even when Content-Length is absent.
use reqwest::Response;

pub const MAX_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug)]
pub enum ReadError {
    Network(reqwest::Error),
    TooLarge,
}

/// Error bodies are only a classification hint. A prefix suffices there,
/// but never present a partial success response as a complete page or JSON.
pub async fn read(mut response: Response, prefix: Option<usize>) -> Result<Vec<u8>, ReadError> {
    let limit = prefix.unwrap_or(MAX_BYTES);
    if prefix.is_none() && response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(ReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ReadError::Network)? {
        let left = limit - bytes.len();
        if chunk.len() >= left && prefix.is_some() {
            bytes.extend_from_slice(&chunk[..left]);
            break;
        }
        if chunk.len() > left {
            return Err(ReadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn stops_on_an_oversized_chunked_body_without_waiting_for_eof() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = socket.accept().await.unwrap();
            stream.readable().await.unwrap();
            let mut request = [0; 2048];
            let _ = stream.read(&mut request).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            stream
                .write_all(format!("{:x}\r\n", MAX_BYTES + 1).as_bytes())
                .await
                .unwrap();
            stream.write_all(&vec![0; MAX_BYTES + 1]).await.unwrap();
            stream.write_all(b"\r\n").await.ok();
            std::future::pending::<()>().await;
        });
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .unwrap();
        assert!(matches!(
            read(response, None).await,
            Err(ReadError::TooLarge)
        ));
        server.abort();
    }
}
