use rand::Rng as _;
use serde_json::{Value, json};

const ID_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// The page the embedded client claims to be embedded on.
pub(crate) const EMBED_URL: &str = "https://www.reddit.com/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Music,
    Web,
    Tv,
    VisionOs,
    /// The TV app as a Samsung Tizen set ships it. Its streams need deciphering but no
    /// proof-of-origin token. The host holds them back for the length of the ads, so it is asked
    /// after the clients that get direct urls.
    TvSamsung,
    /// The YouTube Studio app for iPhone. It is served direct urls with no token, AAC among
    /// them, including for a video made for kids, which visionOS refuses.
    IosProducer,
    /// The player embedded on other sites. YouTube serves it streams without a proof-of-origin
    /// token, so it is the fallback for a track the guest client refuses.
    Embedded,
}

impl Client {
    pub fn name(self) -> &'static str {
        match self {
            Self::Music => "WEB_REMIX",
            Self::Web => "WEB",
            Self::Tv => "TVHTML5",
            Self::VisionOs => "VISIONOS",
            Self::TvSamsung => "TVHTML5",
            Self::IosProducer => "IOS_PRODUCER",
            Self::Embedded => "WEB_EMBEDDED_PLAYER",
        }
    }

    pub fn version(self) -> &'static str {
        match self {
            Self::Music => "1.20260707.12.00",
            Self::Web => "2.20260707.00.00",
            Self::Tv => "7.20260707.07.00",
            Self::VisionOs => "1.02",
            Self::TvSamsung => "5.20260707",
            Self::IosProducer => "0.147.945",
            Self::Embedded => "2.20260708.00.00",
        }
    }

    pub fn id(self) -> u32 {
        match self {
            Self::Music => 67,
            Self::Web => 1,
            Self::Tv => 7,
            Self::VisionOs => 101,
            Self::TvSamsung => 7,
            Self::IosProducer => 92,
            Self::Embedded => 56,
        }
    }

    pub fn user_agent(self) -> &'static str {
        match self {
            Self::Music | Self::Web => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36"
            }
            Self::Embedded => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)"
            }
            Self::Tv => "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version",
            Self::IosProducer => {
                "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)"
            }
            Self::TvSamsung => {
                "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1"
            }
            Self::VisionOs => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"
            }
        }
    }

    pub fn context(self, visitor_data: &str, hl: &str, gl: &str) -> Value {
        let mut client = json!({
            "hl": hl,
            "gl": gl,
            "visitorData": visitor_data,
            "clientName": self.name(),
            "clientVersion": self.version(),
            "userAgent": self.user_agent(),
            "utcOffsetMinutes": 0,
        });
        let extra = match self {
            Self::Music | Self::Web => json!({
                "osName": "Windows",
                "osVersion": "10.0",
                "platform": "DESKTOP",
                "clientFormFactor": "UNKNOWN_FORM_FACTOR",
                "browserName": "Chrome",
                "browserVersion": "125.0.0.0",
                "originalUrl": match self {
                    Self::Web => "https://www.youtube.com",
                    _ => "https://music.youtube.com",
                },
            }),
            // yt-dlp sends the embedded player nothing beyond its name, version and agent.
            Self::Embedded => json!({}),
            Self::Tv => json!({
                "platform": "TV",
                "clientFormFactor": "UNKNOWN_FORM_FACTOR",
            }),
            Self::TvSamsung => json!({
                "deviceMake": "Samsung",
                "deviceModel": "UKS9800",
                "osName": "Tizen",
                "osVersion": "2.4.0",
            }),
            Self::IosProducer => json!({
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.3.2.22D82",
            }),
            Self::VisionOs => json!({
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "osName": "visionOS",
                "osVersion": "26.5.23O471",
            }),
        };
        merge(&mut client, extra);
        if visitor_data.is_empty()
            && let Some(map) = client.as_object_mut()
        {
            map.remove("visitorData");
        }
        let mut context = json!({
            "client": client,
            "user": { "enableSafetyMode": false, "lockedSafetyMode": false },
            "request": { "useSsl": true, "internalExperimentFlags": [] },
        });
        // The embedded player names the site it is embedded on. yt-dlp sends any site that is
        // not YouTube's own.
        if self == Self::Embedded {
            context["thirdParty"] = json!({ "embedUrl": EMBED_URL });
        }
        context
    }
}

pub fn random_string(length: usize) -> String {
    let mut rng = rand::rng();
    (0..length)
        .map(|_| ID_ALPHABET[rng.random_range(0..ID_ALPHABET.len())] as char)
        .collect()
}

fn merge(target: &mut Value, source: Value) {
    if let (Value::Object(target), Value::Object(source)) = (target, source) {
        for (key, value) in source {
            target.insert(key, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_music() {
        let ctx = Client::Music.context("abc", "en", "US");
        assert_eq!(ctx["client"]["clientName"], "WEB_REMIX");
        assert_eq!(ctx["client"]["visitorData"], "abc");
    }

    #[test]
    fn context_drops_an_empty_visitor() {
        let ctx = Client::VisionOs.context("", "en", "US");
        assert_eq!(ctx["client"]["clientName"], "VISIONOS");
        assert!(ctx["client"].get("visitorData").is_none());
    }
}
