use serde_json::Value;

use crate::models::{Album, AlbumKind, AlbumRef, ArtistRef, Playlist, Thumbnail, Track, TrackKind};
use crate::nav::{Nav as _, find_all};
use crate::util::{parse_clock, parse_year};

pub const EXPLICIT_BADGE: &str = "MUSIC_EXPLICIT_BADGE";
const GREY_OUT: &str = "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT";
const ALBUM_PAGE: &str = "MUSIC_PAGE_TYPE_ALBUM";
const PLAYLIST_PAGE: &str = "MUSIC_PAGE_TYPE_PLAYLIST";
const CHANNEL_PAGE: &str = "MUSIC_PAGE_TYPE_USER_CHANNEL";
/// The unix seconds a playlist row can have been added at, from the opening of YouTube in 2005 to
/// the year 2100.
const ADDED_DATES: std::ops::Range<i64> = 1_108_339_200..4_102_444_800;

pub fn thumbnails(node: &Value) -> Vec<Thumbnail> {
    let mut found = Vec::new();
    find_all(node, "thumbnails", &mut found);
    let Some(list) = found.first().and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    let mut thumbs: Vec<Thumbnail> = list
        .iter()
        .filter_map(|thumb| {
            Some(Thumbnail {
                url: thumb.str_at(&["url"])?.to_string(),
                width: thumb.at(&["width"]).and_then(Value::as_u64).unwrap_or(0) as u32,
                height: thumb.at(&["height"]).and_then(Value::as_u64).unwrap_or(0) as u32,
            })
        })
        .collect();
    thumbs.sort_by_key(|thumb| thumb.width);
    thumbs
}

pub fn runs_text(node: &Value) -> Option<String> {
    node.run_text(&[])
}

fn run_browse_id(run: &Value) -> Option<&str> {
    run.str_at(&["navigationEndpoint", "browseEndpoint", "browseId"])
}

pub fn artist_runs(runs: &[Value]) -> Vec<ArtistRef> {
    runs.iter()
        .filter_map(|run| {
            let name = run.str_at(&["text"])?.to_string();
            match run_browse_id(run) {
                Some(id) if id.starts_with("UC") => Some(ArtistRef {
                    name,
                    id: Some(id.to_string()),
                    channel: page_type(run) == Some(CHANNEL_PAGE),
                }),
                _ => None,
            }
        })
        .collect()
}

fn album_run(runs: &[Value]) -> Option<AlbumRef> {
    runs.iter().find_map(|run| {
        let id = run_browse_id(run)?;
        id.starts_with("MPR").then(|| AlbumRef {
            name: run.str_at(&["text"]).unwrap_or_default().to_string(),
            id: Some(id.to_string()),
        })
    })
}

fn plain_artist_runs(runs: &[Value]) -> Vec<ArtistRef> {
    let mut artists = Vec::new();
    for run in runs {
        let text = run.str_at(&["text"]).unwrap_or_default();
        if matches!(text, "" | " • " | ", " | " & ") {
            continue;
        }
        if text.chars().all(|c| c.is_ascii_digit() || c == ':') {
            break;
        }
        artists.push(ArtistRef {
            name: text.to_string(),
            id: run_browse_id(run).map(str::to_string),
            channel: page_type(run) == Some(CHANNEL_PAGE),
        });
    }
    artists
}

pub fn explicit(node: &Value) -> bool {
    let mut badges = Vec::new();
    find_all(node, "musicInlineBadgeRenderer", &mut badges);
    badges
        .iter()
        .any(|badge| badge.str_at(&["icon", "iconType"]) == Some(EXPLICIT_BADGE))
}

pub fn list_item_track(item: &Value) -> Option<Track> {
    let renderer = item
        .at(&["musicResponsiveListItemRenderer"])
        .unwrap_or(item);
    let columns = flex_columns(renderer);
    let first = columns.first()?;
    let title = first.run_text(&["text"])?;
    let video_id = renderer
        .str_at(&["playlistItemData", "videoId"])
        .or_else(|| {
            first.str_at(&[
                "text",
                "runs",
                "0",
                "navigationEndpoint",
                "watchEndpoint",
                "videoId",
            ])
        })
        .or_else(|| {
            renderer.str_at(&[
                "overlay",
                "musicItemThumbnailOverlayRenderer",
                "content",
                "musicPlayButtonRenderer",
                "playNavigationEndpoint",
                "watchEndpoint",
                "videoId",
            ])
        })
        .map(str::to_string);
    let mut artists = Vec::new();
    let mut album = None;
    for column in columns.iter().skip(1) {
        let runs = column.runs(&["text"]);
        artists.extend(artist_runs(runs));
        if album.is_none() {
            album = album_run(runs);
        }
    }
    if artists.is_empty()
        && let Some(second) = columns.get(1)
    {
        artists = plain_artist_runs(second.runs(&["text"]));
    }
    let duration = renderer
        .items(&["fixedColumns"])
        .first()
        .and_then(|column| column.run_text(&["musicResponsiveListItemFixedColumnRenderer", "text"]))
        .or_else(|| {
            // the length ends the subtitle, after an album title that may look like one ("4:44")
            columns.iter().skip(1).rev().find_map(|column| {
                column
                    .runs(&["text"])
                    .iter()
                    // a run that leads to a page is the album's title
                    .filter(|run| run.at(&["navigationEndpoint"]).is_none())
                    .filter_map(|run| run.str_at(&["text"]))
                    .rev()
                    .find(|text| {
                        text.contains(':') && text.chars().all(|c| c.is_ascii_digit() || c == ':')
                    })
                    .map(str::to_string)
            })
        })
        .as_deref()
        .and_then(parse_clock);
    let unavailable = renderer.str_at(&["musicItemRendererDisplayPolicy"]) == Some(GREY_OUT);
    let kind = track_kind(first, album.is_some());
    Some(Track {
        available: video_id.is_some() && !unavailable,
        video_id,
        title,
        artists,
        album,
        duration,
        thumbnails: thumbnails(renderer),
        explicit: explicit(renderer),
        kind,
        set_video_id: renderer
            .str_at(&["playlistItemData", "playlistSetVideoId"])
            .map(str::to_string),
        added_at: added_at(renderer),
        liked: None,
        views: None,
    })
}

/// When a playlist row was added, in unix seconds. YouTube names the field after the vote sort,
/// yet its Newest first and Oldest first orders follow it to the second. A number that cannot be a
/// date since YouTube opened counts as none.
fn added_at(renderer: &Value) -> Option<i64> {
    renderer
        .at(&["playlistItemData", "voteSortValue"])
        .and_then(Value::as_i64)
        .filter(|seconds| ADDED_DATES.contains(seconds))
}

fn track_kind(first_column: &Value, has_album: bool) -> TrackKind {
    let video_type = first_column.str_at(&[
        "text",
        "runs",
        "0",
        "navigationEndpoint",
        "watchEndpoint",
        "watchEndpointMusicSupportedConfigs",
        "watchEndpointMusicConfig",
        "musicVideoType",
    ]);
    match video_type {
        Some("MUSIC_VIDEO_TYPE_ATV") => TrackKind::Song,
        Some(_) => TrackKind::Video,
        None => match has_album {
            true => TrackKind::Song,
            false => TrackKind::Video,
        },
    }
}

pub fn panel_track(item: &Value) -> Option<Track> {
    let renderer = item
        .at(&["playlistPanelVideoRenderer"])
        .or_else(|| {
            item.at(&[
                "playlistPanelVideoWrapperRenderer",
                "primaryRenderer",
                "playlistPanelVideoRenderer",
            ])
        })
        .unwrap_or(item);
    let video_id = renderer.str_at(&["videoId"])?.to_string();
    let title = renderer.run_text(&["title"])?;
    let byline = renderer.runs(&["longBylineText"]);
    let mut artists = artist_runs(byline);
    if artists.is_empty() {
        artists = plain_artist_runs(byline);
    }
    Some(Track {
        available: true,
        video_id: Some(video_id),
        title,
        artists,
        album: album_run(byline),
        duration: renderer
            .run_text(&["lengthText"])
            .as_deref()
            .and_then(parse_clock),
        thumbnails: thumbnails(renderer),
        explicit: explicit(renderer),
        kind: panel_kind(renderer),
        set_video_id: renderer.str_at(&["playlistSetVideoId"]).map(str::to_string),
        added_at: None,
        liked: None,
        views: None,
    })
}

fn panel_kind(renderer: &Value) -> TrackKind {
    let video_type = renderer.str_at(&[
        "navigationEndpoint",
        "watchEndpoint",
        "watchEndpointMusicSupportedConfigs",
        "watchEndpointMusicConfig",
        "musicVideoType",
    ]);
    match video_type {
        Some("MUSIC_VIDEO_TYPE_ATV") | None => TrackKind::Song,
        Some(_) => TrackKind::Video,
    }
}

/// A video card from the artist page "Videos" carousel. Cards without a watch endpoint are
/// skipped, and the view count rides along in the subtitle after the credited artists.
pub fn two_row_video(item: &Value) -> Option<Track> {
    let renderer = item.at(&["musicTwoRowItemRenderer"]).unwrap_or(item);
    let video_id = renderer
        .str_at(&["navigationEndpoint", "watchEndpoint", "videoId"])?
        .to_string();
    let title = renderer.run_text(&["title"])?;
    let unavailable = renderer.str_at(&["musicItemRendererDisplayPolicy"]) == Some(GREY_OUT);
    let runs = renderer.runs(&["subtitle"]);
    let is_views = |text: &str| text.ends_with(" views") || text.ends_with(" view");
    let views = runs
        .iter()
        .filter_map(|run| run.str_at(&["text"]))
        .find(|text| is_views(text))
        .map(str::to_string);
    let credited: Vec<Value> = runs
        .iter()
        .filter(|run| !run.str_at(&["text"]).is_some_and(is_views))
        .cloned()
        .collect();
    Some(Track {
        video_id: Some(video_id),
        title,
        artists: subtitle_artists(&credited),
        album: None,
        duration: None,
        thumbnails: thumbnails(renderer),
        explicit: explicit(renderer),
        available: !unavailable,
        kind: TrackKind::Video,
        set_video_id: None,
        added_at: None,
        liked: None,
        views,
    })
}

pub fn two_row_album(item: &Value) -> Option<Album> {
    let renderer = item.at(&["musicTwoRowItemRenderer"]).unwrap_or(item);
    let browse_id = renderer
        .str_at(&["navigationEndpoint", "browseEndpoint", "browseId"])?
        .to_string();
    if !browse_id.starts_with("MPR") && !browse_id.starts_with("FEmusic_library") {
        return None;
    }
    let title = renderer.run_text(&["title"])?;
    let subtitle_runs = renderer.runs(&["subtitle"]);
    let kind = subtitle_runs
        .iter()
        .filter_map(|run| run.str_at(&["text"]))
        .find_map(album_kind)
        .unwrap_or(AlbumKind::Album);
    let year = subtitle_runs
        .iter()
        .filter_map(|run| run.str_at(&["text"]))
        .find_map(parse_year);
    let artists = subtitle_artists(subtitle_runs);
    let playlist_id = renderer
        .str_at(&[
            "thumbnailOverlay",
            "musicItemThumbnailOverlayRenderer",
            "content",
            "musicPlayButtonRenderer",
            "playNavigationEndpoint",
            "watchPlaylistEndpoint",
            "playlistId",
        ])
        .map(str::to_string);
    Some(Album {
        browse_id,
        playlist_id,
        title,
        artists,
        kind,
        year,
        track_count: None,
        explicit: explicit(renderer),
        thumbnails: thumbnails(renderer),
    })
}

pub fn list_item_album(item: &Value) -> Option<Album> {
    let renderer = item
        .at(&["musicResponsiveListItemRenderer"])
        .unwrap_or(item);
    if page_type(renderer) != Some(ALBUM_PAGE) {
        return None;
    }
    let browse_id = browse_id(renderer)?.to_string();
    let columns = flex_columns(renderer);
    let title = columns.first()?.run_text(&["text"])?;
    let runs = subtitle_column(&columns);
    let texts = || runs.iter().filter_map(|run| run.str_at(&["text"]));
    Some(Album {
        browse_id,
        playlist_id: overlay_playlist_id(renderer),
        title,
        artists: subtitle_artists(runs),
        kind: texts().find_map(album_kind).unwrap_or(AlbumKind::Album),
        year: texts().find_map(parse_year),
        track_count: None,
        explicit: explicit(renderer),
        thumbnails: thumbnails(renderer),
    })
}

pub fn album_kind(text: &str) -> Option<AlbumKind> {
    match text {
        "Album" => Some(AlbumKind::Album),
        "Single" => Some(AlbumKind::Single),
        "EP" => Some(AlbumKind::Ep),
        "Compilation" => Some(AlbumKind::Compilation),
        _ => None,
    }
}

pub fn two_row_playlist(item: &Value) -> Option<Playlist> {
    let renderer = item.at(&["musicTwoRowItemRenderer"]).unwrap_or(item);
    let browse_id = renderer.str_at(&["navigationEndpoint", "browseEndpoint", "browseId"])?;
    if !browse_id.starts_with("VL") {
        return None;
    }
    let title = renderer.run_text(&["title"])?;
    let subtitle_runs = renderer.runs(&["subtitle"]);
    let owned = has_icon(renderer, "DELETE");
    let (author, author_id) = author(subtitle_runs, owned);
    let track_count = subtitle_runs
        .iter()
        .filter_map(|run| run.str_at(&["text"]))
        .find_map(count_from_text);
    Some(Playlist {
        id: browse_id.trim_start_matches("VL").to_string(),
        title,
        author,
        author_id,
        owned,
        public: privacy(renderer),
        track_count,
        thumbnails: thumbnails(renderer),
    })
}

pub fn list_item_playlist(item: &Value) -> Option<Playlist> {
    let renderer = item
        .at(&["musicResponsiveListItemRenderer"])
        .unwrap_or(item);
    if page_type(renderer) != Some(PLAYLIST_PAGE) {
        return None;
    }
    let browse_id = browse_id(renderer)?;
    let columns = flex_columns(renderer);
    let title = columns.first()?.run_text(&["text"])?;
    let runs = subtitle_column(&columns);
    let owned = has_icon(renderer, "DELETE");
    let (author, author_id) = author(runs, owned);
    Some(Playlist {
        id: browse_id.trim_start_matches("VL").to_string(),
        title,
        author,
        author_id,
        owned,
        public: privacy(renderer),
        track_count: runs
            .iter()
            .filter_map(|run| run.str_at(&["text"]))
            .find_map(count_from_text),
        thumbnails: thumbnails(renderer),
    })
}

fn has_icon(renderer: &Value, wanted: &str) -> bool {
    let mut icons = Vec::new();
    crate::nav::find_all(renderer, "iconType", &mut icons);
    icons
        .into_iter()
        .filter_map(Value::as_str)
        .any(|icon| icon == wanted)
}

fn privacy(renderer: &Value) -> Option<bool> {
    match has_icon(renderer, "PRIVACY_PUBLIC") {
        true => Some(true),
        false => has_icon(renderer, "PRIVACY_PRIVATE").then_some(false),
    }
}

pub fn count_from_text(text: &str) -> Option<u32> {
    let head = text.split_whitespace().next()?;
    let tail = text.split_whitespace().nth(1)?;
    if !tail.starts_with("song") && !tail.starts_with("track") {
        return None;
    }
    head.replace(',', "").parse().ok()
}

pub fn shelf_continuation(node: &Value) -> Option<String> {
    node.str_at(&["continuations", "0", "nextContinuationData", "continuation"])
        .map(str::to_string)
}

pub fn find_renderer<'a>(response: &'a Value, key: &str) -> Option<&'a Value> {
    let mut found = Vec::new();
    find_all(response, key, &mut found);
    found.into_iter().next()
}

pub fn find_renderers<'a>(response: &'a Value, key: &str) -> Vec<&'a Value> {
    let mut found = Vec::new();
    find_all(response, key, &mut found);
    found
}

fn flex_columns(renderer: &Value) -> Vec<&Value> {
    renderer
        .items(&["flexColumns"])
        .iter()
        .filter_map(|column| column.at(&["musicResponsiveListItemFlexColumnRenderer"]))
        .collect()
}

fn subtitle_column<'a>(columns: &[&'a Value]) -> &'a [Value] {
    columns
        .get(1)
        .map_or(&[] as &[Value], |column| column.runs(&["text"]))
}

fn page_type(renderer: &Value) -> Option<&str> {
    renderer.str_at(&[
        "navigationEndpoint",
        "browseEndpoint",
        "browseEndpointContextSupportedConfigs",
        "browseEndpointContextMusicConfig",
        "pageType",
    ])
}

pub(crate) fn browse_id(renderer: &Value) -> Option<&str> {
    renderer.str_at(&["navigationEndpoint", "browseEndpoint", "browseId"])
}

fn overlay_playlist_id(renderer: &Value) -> Option<String> {
    let play = renderer.at(&[
        "overlay",
        "musicItemThumbnailOverlayRenderer",
        "content",
        "musicPlayButtonRenderer",
        "playNavigationEndpoint",
    ])?;
    play.str_at(&["watchPlaylistEndpoint", "playlistId"])
        .or_else(|| play.str_at(&["watchEndpoint", "playlistId"]))
        .map(str::to_string)
}

fn subtitle_artists(runs: &[Value]) -> Vec<ArtistRef> {
    let artists = artist_runs(runs);
    if !artists.is_empty() {
        return artists;
    }
    runs.iter()
        .filter_map(|run| run.str_at(&["text"]))
        .filter(|text| {
            !matches!(*text, " • " | ", " | " & ")
                && album_kind(text).is_none()
                && parse_year(text).is_none()
        })
        .map(|text| ArtistRef {
            name: text.to_string(),
            id: None,
            channel: false,
        })
        .collect()
}

/// Who made a playlist and the channel they go by, read off the line under its title. A playlist
/// of the listener's own names nobody, and a name that links nowhere has no channel.
fn author(runs: &[Value], owned: bool) -> (Option<String>, Option<String>) {
    if owned {
        return (None, None);
    }
    match linked_author(runs) {
        Some((name, id)) => (Some(name), Some(id)),
        None => (plain_author(runs).map(str::to_string), None),
    }
}

/// The first name among `runs` that links to a channel, and that channel.
pub(crate) fn linked_author(runs: &[Value]) -> Option<(String, String)> {
    runs.iter().find_map(|run| {
        let id = run_browse_id(run).filter(|id| id.starts_with("UC"))?;
        Some((run.str_at(&["text"])?.to_string(), id.to_string()))
    })
}

/// Who a playlist's page credits beside the stack of avatars in its `header`, with their channel
/// when the stack leads to one.
pub(crate) fn stacked_author(header: &Value) -> Option<(String, Option<String>)> {
    let stack = header.at(&["facepile", "avatarStackViewModel"])?;
    let name = stack.str_at(&["text", "content"])?.to_string();
    let id = stack
        .str_at(&[
            "rendererContext",
            "commandContext",
            "onTap",
            "innertubeCommand",
            "browseEndpoint",
            "browseId",
        ])
        .filter(|id| id.starts_with("UC"))
        .map(str::to_string);
    Some((name, id))
}

fn plain_author(runs: &[Value]) -> Option<&str> {
    runs.iter()
        .filter_map(|run| run.str_at(&["text"]))
        .find(|text| {
            !matches!(*text, " • " | ", ")
                && !text.starts_with("Playlist")
                && !text.contains("view")
                && !text.contains("song")
                && !text.contains("track")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_list_item() {
        let item = json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": { "videoId": "abc123", "playlistSetVideoId": "set1" },
                "flexColumns": [
                    { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [
                        { "text": "Song Title", "navigationEndpoint": { "watchEndpoint": { "videoId": "abc123" } } }
                    ] } } },
                    { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [
                        { "text": "Artist", "navigationEndpoint": { "browseEndpoint": { "browseId": "UCxyz" } } },
                        { "text": " • " },
                        { "text": "Album", "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_1" } } }
                    ] } } }
                ],
                "fixedColumns": [
                    { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [ { "text": "3:21" } ] } } }
                ],
                "thumbnail": { "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [
                    { "url": "https://img", "width": 60, "height": 60 }
                ] } } },
                "badges": [ { "musicInlineBadgeRenderer": { "icon": { "iconType": "MUSIC_EXPLICIT_BADGE" } } } ]
            }
        });
        let track = list_item_track(&item).unwrap();
        assert_eq!(track.video_id.as_deref(), Some("abc123"));
        assert_eq!(track.title, "Song Title");
        assert_eq!(track.artists.len(), 1);
        assert_eq!(track.artists[0].id.as_deref(), Some("UCxyz"));
        assert_eq!(track.album.as_ref().unwrap().id.as_deref(), Some("MPREb_1"));
        assert_eq!(track.duration, Some(std::time::Duration::from_secs(201)));
        assert!(track.explicit);
        assert!(track.available);
        assert_eq!(track.set_video_id.as_deref(), Some("set1"));
    }

    #[test]
    fn parses_panel_track() {
        let item = json!({
            "playlistPanelVideoRenderer": {
                "videoId": "vid1",
                "title": { "runs": [ { "text": "Radio Song" } ] },
                "lengthText": { "runs": [ { "text": "2:04" } ] },
                "longBylineText": { "runs": [
                    { "text": "Someone", "navigationEndpoint": { "browseEndpoint": { "browseId": "UCa" } } },
                    { "text": " • " },
                    { "text": "An Album", "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_2" } } }
                ] },
                "playlistSetVideoId": "set9"
            }
        });
        let track = panel_track(&item).unwrap();
        assert_eq!(track.video_id.as_deref(), Some("vid1"));
        assert_eq!(track.artists[0].name, "Someone");
        assert_eq!(track.album.as_ref().unwrap().name, "An Album");
        assert_eq!(track.set_video_id.as_deref(), Some("set9"));
    }

    #[test]
    fn parses_two_row_album() {
        let item = json!({
            "musicTwoRowItemRenderer": {
                "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_9" } },
                "title": { "runs": [ { "text": "Great Album" } ] },
                "subtitle": { "runs": [
                    { "text": "Album" }, { "text": " • " },
                    { "text": "Artist", "navigationEndpoint": { "browseEndpoint": { "browseId": "UCb" } } },
                    { "text": " • " }, { "text": "2019" }
                ] }
            }
        });
        let album = two_row_album(&item).unwrap();
        assert_eq!(album.browse_id, "MPREb_9");
        assert_eq!(album.kind, AlbumKind::Album);
        assert_eq!(album.year, Some(2019));
        assert_eq!(album.artists[0].name, "Artist");
    }

    #[test]
    fn a_playlist_names_the_channel_of_its_author() {
        let page = |id: &str, kind: &str| {
            json!({ "browseEndpoint": {
                "browseId": id,
                "browseEndpointContextSupportedConfigs": {
                    "browseEndpointContextMusicConfig": { "pageType": kind }
                }
            } })
        };
        let playlist = |runs: Value| {
            list_item_playlist(&json!({
                "navigationEndpoint": page("VLPL1", PLAYLIST_PAGE),
                "flexColumns": [
                    { "musicResponsiveListItemFlexColumnRenderer": {
                        "text": { "runs": [{ "text": "Mixtape" }] }
                    } },
                    { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": runs } } }
                ]
            }))
            .unwrap()
        };

        let person = playlist(json!([
            { "text": "Someone", "navigationEndpoint": page("UCsomeone", CHANNEL_PAGE) },
            { "text": " • " },
            { "text": "33K views" }
        ]));
        assert_eq!(person.author.as_deref(), Some("Someone"));
        assert_eq!(person.author_id.as_deref(), Some("UCsomeone"));

        let service = playlist(json!([
            { "text": "YouTube Music" }, { "text": " • " }, { "text": "50 songs" }
        ]));
        assert_eq!(service.author.as_deref(), Some("YouTube Music"));
        assert_eq!(service.author_id, None);
    }

    #[test]
    fn a_playlist_page_credits_the_channel_beside_its_avatars() {
        let header = json!({ "facepile": { "avatarStackViewModel": {
            "text": { "content": "Someone" },
            "rendererContext": { "commandContext": { "onTap": { "innertubeCommand": {
                "browseEndpoint": { "browseId": "UCsomeone" }
            } } } }
        } } });
        assert_eq!(
            stacked_author(&header),
            Some(("Someone".to_string(), Some("UCsomeone".to_string())))
        );
        let service = json!({ "facepile": { "avatarStackViewModel": {
            "text": { "content": "YouTube Music" }
        } } });
        assert_eq!(
            stacked_author(&service),
            Some(("YouTube Music".to_string(), None))
        );
    }

    #[test]
    fn a_playlist_row_tells_when_it_was_added() {
        let row = |value: Value| {
            list_item_track(&json!({
                "playlistItemData": { "videoId": "song", "voteSortValue": value },
                "flexColumns": [{ "musicResponsiveListItemFlexColumnRenderer": {
                    "text": { "runs": [{ "text": "Song" }] }
                } }]
            }))
            .unwrap()
            .added_at
        };
        assert_eq!(row(json!(1_760_051_523)), Some(1_760_051_523));
        assert_eq!(row(json!(3)), None);
        assert_eq!(row(Value::Null), None);
    }

    #[test]
    fn counts() {
        assert_eq!(count_from_text("34 songs"), Some(34));
        assert_eq!(count_from_text("1 song"), Some(1));
        assert_eq!(count_from_text("1,204 songs"), Some(1204));
        assert_eq!(count_from_text("2016"), None);
    }
}
