//! Telling YouTube Music that the account listened to a track, so the play lands in the
//! account's listening history and counts towards its Recap.

use anyhow::{Context as _, Result};
use serde_json::Value;

use crate::client::YtMusic;
use crate::context::{Client, random_string};
use crate::player::{playability, web_request};

/// Where the web player sends its playback ping. The player answer names `s.youtube.com`, whose
/// requests the signed-in headers of the YouTube Music page do not match.
const PING_ORIGIN: &str = "https://music.youtube.com/";

impl YtMusic {
    /// Records that the signed-in account started listening to `video_id`, the way the YouTube
    /// Music web player does. It asks the signed-in player for the track's playback ping and
    /// sends it under the same playback nonce. A guest keeps no history, so for one this does
    /// nothing.
    pub async fn record_play(&self, video_id: &str) -> Result<()> {
        if !self.is_authenticated() {
            return Ok(());
        }
        let url = self.play_ping(video_id).await?;
        self.ping(&url).await?;
        log::debug!("history: recorded a play of {video_id}");
        Ok(())
    }

    /// The ping that records a new playback of `video_id`, from the YouTube Music player. An
    /// answer without one fails with the player's own reason.
    async fn play_ping(&self, video_id: &str) -> Result<String> {
        let cpn = random_string(16);
        let payload = web_request(video_id, &cpn, self.solver().await?.sts());
        let response = self.execute("player", Client::Music, payload).await?;
        playback_ping(&response, &cpn).with_context(|| {
            let found = playability(&response);
            let reason = found.reason.unwrap_or(found.status);
            format!("the player names no playback ping for {video_id} ({reason})")
        })
    }
}

/// The playback ping a player answer names, moved to [`PING_ORIGIN`] and carrying the parameters
/// the web player adds: the stats version, the client and the playback nonce `cpn`.
fn playback_ping(response: &Value, cpn: &str) -> Option<String> {
    let base = response
        .pointer("/playbackTracking/videostatsPlaybackUrl/baseUrl")
        .and_then(Value::as_str)?;
    let named = reqwest::Url::parse(base).ok()?;
    let mut url = reqwest::Url::parse(PING_ORIGIN).ok()?;
    url.set_path(named.path());
    url.set_query(named.query());
    url.query_pairs_mut()
        .append_pair("ver", "2")
        .append_pair("c", Client::Music.name())
        .append_pair("cpn", cpn);
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn moves_the_ping_and_adds_the_nonce() {
        let response = json!({
            "playbackTracking": {
                "videostatsPlaybackUrl": {
                    "baseUrl": "https://s.youtube.com/api/stats/playback?cl=1&docid=abc&ei=x"
                }
            }
        });
        let url = playback_ping(&response, "nonce").unwrap();
        assert_eq!(
            url,
            "https://music.youtube.com/api/stats/playback?cl=1&docid=abc&ei=x&ver=2&c=WEB_REMIX&cpn=nonce"
        );
    }

    #[test]
    fn a_ping_never_leaves_the_host_or_https() {
        let response = json!({ "playbackTracking": { "videostatsPlaybackUrl": {
            "baseUrl": "http://user:pass@s.youtube.com:81/api/stats/playback?cl=1"
        } } });
        assert_eq!(
            playback_ping(&response, "nonce").unwrap(),
            "https://music.youtube.com/api/stats/playback?cl=1&ver=2&c=WEB_REMIX&cpn=nonce"
        );
    }

    #[test]
    fn needs_a_ping() {
        assert!(playback_ping(&json!({}), "nonce").is_none());
    }

    #[tokio::test]
    #[ignore = "asks the youtube music player for a track"]
    async fn the_player_names_a_ping() {
        let url = YtMusic::anonymous()
            .play_ping("7gOCXYuXgsM")
            .await
            .expect("the player names a playback ping");
        assert!(url.contains("/api/stats/playback?"), "{url}");
    }
}
