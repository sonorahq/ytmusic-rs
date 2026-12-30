use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thumbnail {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArtistRef {
    pub name: String,
    pub id: Option<String>,
    /// True when the credit links to a plain YouTube channel and not an artist page, as on covers,
    /// edits and reactions anyone can upload.
    #[serde(default)]
    pub channel: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlbumRef {
    pub name: String,
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TrackKind {
    #[default]
    Song,
    Video,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Track {
    pub video_id: Option<String>,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub album: Option<AlbumRef>,
    pub duration: Option<Duration>,
    pub thumbnails: Vec<Thumbnail>,
    pub explicit: bool,
    pub available: bool,
    pub kind: TrackKind,
    pub set_video_id: Option<String>,
    /// When the track went into the playlist it was read from, in unix seconds. On Liked Music
    /// that is the time of the like.
    #[serde(default)]
    pub added_at: Option<i64>,
    pub liked: Option<bool>,
    pub views: Option<String>,
}

impl Track {
    pub fn is_video(&self) -> bool {
        matches!(self.kind, TrackKind::Video)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AlbumKind {
    Album,
    Single,
    Ep,
    Compilation,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Album {
    pub browse_id: String,
    pub playlist_id: Option<String>,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub kind: AlbumKind,
    pub year: Option<i32>,
    pub track_count: Option<u32>,
    /// Whether the release carries the explicit badge.
    #[serde(default)]
    pub explicit: bool,
    pub thumbnails: Vec<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlbumDetail {
    pub album: Album,
    pub description: Option<String>,
    pub duration_text: Option<String>,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    /// The channel of `author`. A playlist of the listener's own and one YouTube Music made
    /// name none.
    #[serde(default)]
    pub author_id: Option<String>,
    pub owned: bool,
    pub public: Option<bool>,
    pub track_count: Option<u32>,
    pub thumbnails: Vec<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlaylistDetail {
    pub playlist: Playlist,
    pub public: bool,
    pub tracks: Vec<Track>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlaylistPage {
    pub tracks: Vec<Track>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Artist {
    pub browse_id: String,
    pub name: String,
    pub description: Option<String>,
    pub subscribers: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    pub top_tracks: Vec<Track>,
    /// The ranked playlist linked by the top songs shelf. YouTube limits its length, and
    /// pages without a linked playlist leave this absent.
    #[serde(default)]
    pub songs: Option<String>,
    pub albums: Vec<Album>,
    pub singles: Vec<Album>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Profile {
    pub name: String,
    pub email: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    /// The channel the account acts as. Only [`YtMusic::profile`](crate::YtMusic::profile) of a
    /// signed-in client learns it, and an account that never made a channel has none.
    #[serde(default)]
    pub channel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub profile: Profile,
    pub page_id: Option<String>,
}

impl Identity {
    pub fn key(&self) -> String {
        match (&self.page_id, &self.profile.email) {
            (Some(page), _) => page.clone(),
            (None, Some(handle)) => handle.clone(),
            (None, None) => self.profile.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioFormat {
    pub itag: u32,
    pub url: String,
    pub mime: String,
    pub codec: String,
    pub bitrate: u32,
    pub duration: Option<Duration>,
    pub content_length: Option<u64>,
    pub loudness_db: Option<f32>,
    pub user_agent: &'static str,
}

pub fn best_thumbnail(thumbnails: &[Thumbnail]) -> Option<&Thumbnail> {
    thumbnails.iter().max_by_key(|t| t.width)
}
