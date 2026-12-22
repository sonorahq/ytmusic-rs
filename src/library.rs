use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::browse::MAX_PAGES;
use crate::client::{NetworkBlocked, YtMusic};
use crate::context::Client;
use crate::dedup;
use crate::models::{Album, Identity, Playlist, Profile, Track, TrackKind};
use crate::nav::{Nav as _, find_all};
use crate::parse;

pub const LIKED_SONGS: &str = "LM";
const LIBRARY_ALBUMS: &str = "FEmusic_liked_albums";
const LIBRARY_PLAYLISTS: &str = "FEmusic_liked_playlists";
const RESOLVE_CONCURRENCY: usize = 6;

/// How long no video is searched for after Google refused the network. Asking on keeps the
/// network refused for longer.
const RESOLVE_PAUSE: Duration = Duration::from_secs(10 * 60);

/// The turns the searches for the songs behind videos take, over every list being read at once.
pub(crate) struct Resolving {
    turns: Semaphore,
    refused: Mutex<Option<Instant>>,
}

impl Default for Resolving {
    fn default() -> Self {
        Self {
            turns: Semaphore::new(RESOLVE_CONCURRENCY),
            refused: Mutex::new(None),
        }
    }
}

impl Resolving {
    /// Waits for a free turn, or answers `None` while Google refuses the network.
    async fn turn(&self) -> Option<SemaphorePermit<'_>> {
        let turn = self.turns.acquire().await.ok()?;
        let refused = *self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        match refused {
            Some(at) if at.elapsed() < RESOLVE_PAUSE => None,
            _ => Some(turn),
        }
    }

    fn pause(&self) {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
}

impl YtMusic {
    pub async fn liked_songs(&self) -> Result<Vec<Track>> {
        let detail = self.playlist(LIKED_SONGS).await?;
        Ok(dedup::collapse(detail.tracks))
    }

    pub async fn track_duration(&self, video_id: &str) -> Option<std::time::Duration> {
        let response = self
            .execute("next", Client::Music, json!({ "videoId": video_id }))
            .await
            .ok()?;
        parse::find_renderers(&response, "playlistPanelVideoRenderer")
            .into_iter()
            .find_map(|renderer| renderer.run_text(&["lengthText"]))
            .as_deref()
            .and_then(crate::util::parse_clock)
    }

    pub async fn resolve_song(&self, track: &Track) -> Result<Option<Track>> {
        if !track.is_video() {
            return Ok(None);
        }
        let query = dedup::search_query(track);
        let candidates = self.search_songs_with(&query, false).await?;
        Ok(dedup::best_song_match(track, candidates))
    }

    pub async fn liked_songs_resolved(self: &std::sync::Arc<Self>) -> Result<Vec<Track>> {
        let raw = self.liked_songs().await?;
        let resolved = self.resolve_videos(raw).await;
        Ok(dedup::collapse(resolved))
    }

    /// The song behind a video, from the cache or from a search that waits its turn. None are sent
    /// for a while after Google refuses the network. Only an answer is cached, since a search that
    /// failed says nothing about the song.
    async fn song_for(&self, video_id: String, track: &Track) -> Option<Track> {
        if let Some(cached) = self.resolve_cache.get(&video_id).await {
            return cached;
        }
        let _turn = self.resolving.turn().await?;
        match self.resolve_song(track).await {
            Ok(song) => {
                self.resolve_cache.put(video_id, song.clone()).await;
                song
            }
            Err(error) => {
                if error.is::<NetworkBlocked>() {
                    self.resolving.pause();
                }
                None
            }
        }
    }

    pub async fn swap_playable(self: &std::sync::Arc<Self>, tracks: Vec<Track>) -> Vec<Track> {
        let mut tasks = tokio::task::JoinSet::new();
        for (index, mut track) in tracks.into_iter().enumerate() {
            let api = self.clone();
            tasks.spawn(async move {
                let Some(video_id) = track.video_id.clone().filter(|_| track.is_video()) else {
                    return (index, track);
                };
                let song = api.song_for(video_id, &track).await;
                if let Some(song) = song {
                    track.video_id = song.video_id;
                    if song.duration.is_some() {
                        track.duration = song.duration;
                    }
                    track.kind = TrackKind::Song;
                    if track.album.is_none() {
                        track.album = song.album;
                    }
                }
                (index, track)
            });
        }
        let mut resolved: Vec<(usize, Track)> = Vec::new();
        while let Some(result) = tasks.join_next().await {
            if let Ok(pair) = result {
                resolved.push(pair);
            }
        }
        self.resolve_cache.flush().await;
        resolved.sort_by_key(|(index, _)| *index);
        resolved.into_iter().map(|(_, track)| track).collect()
    }

    pub async fn resolve_videos(self: &std::sync::Arc<Self>, tracks: Vec<Track>) -> Vec<Track> {
        let mut tasks = tokio::task::JoinSet::new();
        for (index, track) in tracks.into_iter().enumerate() {
            let api = self.clone();
            tasks.spawn(async move {
                if !track.is_video() {
                    return (index, track);
                }
                let Some(video_id) = track.video_id.clone() else {
                    return (index, track);
                };
                let song = api.song_for(video_id, &track).await;
                (index, song.unwrap_or(track))
            });
        }
        let mut resolved: Vec<(usize, Track)> = Vec::new();
        while let Some(result) = tasks.join_next().await {
            if let Ok(pair) = result {
                resolved.push(pair);
            }
        }
        self.resolve_cache.flush().await;
        resolved.sort_by_key(|(index, _)| *index);
        resolved.into_iter().map(|(_, track)| track).collect()
    }

    pub async fn library_albums(&self) -> Result<Vec<Album>> {
        self.library_grid(LIBRARY_ALBUMS, parse::two_row_album)
            .await
    }

    pub async fn library_playlists(&self) -> Result<Vec<Playlist>> {
        let mut playlists = self
            .library_grid(LIBRARY_PLAYLISTS, parse::two_row_playlist)
            .await?;
        playlists.retain(|playlist| playlist.id != LIKED_SONGS);
        Ok(playlists)
    }

    /// Every item `read` accepts on a library grid. The grid sends about two dozen items a page,
    /// so later pages are fetched until it runs out or `MAX_PAGES` is reached, and a page that
    /// fails fails the whole list.
    async fn library_grid<T>(
        &self,
        browse_id: &str,
        read: fn(&Value) -> Option<T>,
    ) -> Result<Vec<T>> {
        let mut response = self
            .execute("browse", Client::Music, json!({ "browseId": browse_id }))
            .await?;
        let mut items = Vec::new();
        let mut pages = 0;
        loop {
            items.extend(
                parse::find_renderers(&response, "musicTwoRowItemRenderer")
                    .into_iter()
                    .filter_map(read),
            );
            pages += 1;
            let Some(token) = grid_continuation(&response).filter(|_| pages < MAX_PAGES) else {
                break;
            };
            response = self
                .execute("browse", Client::Music, json!({ "continuation": token }))
                .await?;
        }
        Ok(items)
    }

    pub async fn profile(&self) -> Result<Profile> {
        match self.is_cookie_auth() {
            true => self.profile_from_menu().await,
            false => self.profile_from_accounts().await,
        }
    }

    async fn profile_from_menu(&self) -> Result<Profile> {
        let response = self
            .execute("account/account_menu", Client::Music, json!({}))
            .await?;
        let Some(account) = parse::find_renderer(&response, "activeAccountHeaderRenderer") else {
            log::debug!(
                "profile: account_menu has no active account, response holds {}",
                fields(&response)
            );
            anyhow::bail!("account menu has no active account");
        };
        log::debug!(
            "profile: activeAccountHeaderRenderer holds {}",
            fields(account)
        );
        Ok(profile(account))
    }
    pub async fn identities(&self) -> Result<Vec<Identity>> {
        let response = self
            .execute(
                "account/accounts_list",
                Client::Web,
                json!({ "requestType": "ACCOUNTS_LIST_REQUEST_TYPE_ACCOUNT_SWITCHER" }),
            )
            .await;
        let found: Vec<Identity> = match &response {
            Ok(response) => parse::find_renderers(response, "accountItem")
                .into_iter()
                .filter(|item| item.at(&["isDisabled"]).and_then(Value::as_bool) != Some(true))
                .map(identity)
                .collect(),
            Err(error) => {
                log::debug!("identities: the account switcher did not answer: {error:#}");
                Vec::new()
            }
        };
        log::debug!(
            "identities: authuser {} sees {} in the switcher",
            self.authuser(),
            found.len()
        );
        if !found.is_empty() {
            return Ok(found);
        }
        if let Ok(response) = &response {
            log::debug!(
                "identities: the switcher named no account, response holds {}",
                fields(response)
            );
        }
        Ok(vec![Identity {
            profile: self.profile().await?,
            page_id: None,
        }])
    }

    async fn profile_from_accounts(&self) -> Result<Profile> {
        let response = self
            .execute("account/accounts_list", Client::Tv, json!({}))
            .await?;
        let Some(account) = parse::find_renderer(&response, "accountItem") else {
            log::debug!(
                "profile: accounts_list has no accountItem, response holds {}",
                fields(&response)
            );
            anyhow::bail!("accounts list has no account");
        };
        log::debug!("profile: accountItem holds {}", fields(account));
        Ok(profile(account))
    }
}

fn identity(item: &Value) -> Identity {
    Identity {
        profile: profile(item),
        page_id: page_id(item),
    }
}

fn profile(node: &Value) -> Profile {
    let email = node
        .run_text(&["channelHandle"])
        .or_else(|| node.run_text(&["email"]))
        .or_else(|| node.run_text(&["accountByline"]));
    let name = node
        .run_text(&["accountName"])
        .or_else(|| email.clone())
        .unwrap_or_else(|| "YouTube Music".to_string());
    Profile {
        name,
        email,
        thumbnails: parse::thumbnails(node),
    }
}

fn page_id(item: &Value) -> Option<String> {
    let mut found = Vec::new();
    find_all(item, "pageIdToken", &mut found);
    found
        .into_iter()
        .find_map(|token| token.str_at(&["pageId"]).map(str::to_string))
}

/// The names of the top-level fields of `value`, for a log line. Account responses carry the
/// user's name, handle and email, so a log lists the fields it found and never their contents.
fn fields(value: &Value) -> String {
    match value.as_object() {
        Some(object) => object
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        None => "no object".to_string(),
    }
}

/// The token for a library grid's next page. Only the grid's own continuation counts, since the
/// sort chips on the same page carry reload tokens that would start the grid over.
fn grid_continuation(response: &Value) -> Option<String> {
    parse::find_renderers(response, "gridRenderer")
        .into_iter()
        .chain(parse::find_renderers(response, "gridContinuation"))
        .find_map(parse::shelf_continuation)
}
