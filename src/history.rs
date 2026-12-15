//! Telling YouTube Music that the account listened to a track, so the play lands in the
//! account's listening history and counts towards its Recap.

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::client::YtMusic;
use crate::context::{Client, random_string};

/// The host the web player sends its playback ping to. The player answer names
/// `s.youtube.com`, whose requests the signed-in headers of the YouTube Music page do not match.
const PING_HOST: &str = "music.youtube.com";

impl YtMusic {
    /// Records that the signed-in account started listening to `video_id`, the way the YouTube
    /// Music web player does. It asks the signed-in player for the track's playback ping and
    /// sends it under the same playback nonce. A guest keeps no history, so for one this does
    /// nothing.
    pub async fn record_play(&self, video_id: &str) -> Result<()> {
        if !self.is_authenticated() {
            return Ok(());
        }
        let solver = self.solver().await?;
        let cpn = random_string(16);
        let payload = json!({
            "videoId": video_id,
            "cpn": cpn,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "playbackContext": {
                "contentPlaybackContext": {
                    "html5Preference": "HTML5_PREF_WANTS",
                    "signatureTimestamp": solver.sts(),
                }
            },
        });
        let response = self.execute("player", Client::Music, payload).await?;
        let url = playback_ping(&response, &cpn).with_context(|| {
            format!(
                "the player names no playback ping for {video_id} (status: {:?})",
                response.pointer("/playabilityStatus/status")
            )
        })?;
        self.ping(&url).await?;
        log::debug!("history: recorded a play of {video_id}");
        Ok(())
    }
}

/// The playback ping a player answer names, moved to [`PING_HOST`] and carrying the parameters
/// the web player adds: the stats version, the client and the playback nonce `cpn`.
fn playback_ping(response: &Value, cpn: &str) -> Option<String> {
    let base = response
        .pointer("/playbackTracking/videostatsPlaybackUrl/baseUrl")
        .and_then(Value::as_str)?;
    let mut url = reqwest::Url::parse(base).ok()?;
    url.set_host(Some(PING_HOST)).ok()?;
    url.query_pairs_mut()
        .append_pair("ver", "2")
        .append_pair("c", Client::Music.name())
        .append_pair("cpn", cpn);
    Some(url.into())
}

#[cfg(test)]
mod tests {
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
    fn needs_a_ping() {
        assert!(playback_ping(&json!({}), "nonce").is_none());
    }
}
