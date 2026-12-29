//! Reading http answers with a limit on what they may unpack to, since a small compressed one can
//! otherwise fill the memory. Errors leave the address out, because stream addresses are signed
//! and carry the listener's ip address, and errors end up in logs.

use anyhow::{Result, ensure};

/// The most an answer may hold. The largest ones YouTube sends are its pages and player scripts
/// of a few megabytes.
const LARGEST: usize = 32 * 1024 * 1024;

/// The body of `response`. Fails once it holds more than [`LARGEST`] bytes.
pub(crate) async fn bytes(response: reqwest::Response) -> Result<Vec<u8>> {
    bytes_within(response, LARGEST).await
}

/// The body of `response` as text, with anything that is not UTF-8 replaced.
pub(crate) async fn text(response: reqwest::Response) -> Result<String> {
    let body = bytes(response).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The body of `response`. Fails once it holds more than `most` bytes.
pub(crate) async fn bytes_within(mut response: reqwest::Response, most: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            chunk.len() <= most - body.len(),
            "the answer is larger than {most} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(body: &'static str) -> reqwest::Response {
        reqwest::Response::from(http::Response::new(body))
    }

    #[tokio::test]
    async fn an_answer_past_the_limit_is_refused() {
        assert_eq!(bytes_within(response("four"), 4).await.unwrap(), b"four");
        assert!(bytes_within(response("fives"), 4).await.is_err());
    }
}
