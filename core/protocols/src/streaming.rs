//! Stream adapters: HLS (`.m3u8`) and MPEG-DASH (`.mpd`).
//!
//! Both adapters present a playlist of media segments as one download: the
//! probe reports an unknown size with no byte-range support, so the engine
//! runs its single-stream path, and `fetch` returns a stream that pulls the
//! segments in order and yields their bytes. The result is one file written
//! straight to disk with the engine's usual atomic rename and checksum.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt};
use url::Url;
use ude_net::{ByteStream, Fetched, HttpClient};

use crate::{ProbeInfo, ProtocolAdapter, ProtocolError};

/// Build a single stream by downloading `segments` one after another.
fn concat_stream(client: Arc<HttpClient>, segments: Vec<Url>) -> ByteStream {
    struct State {
        client: Arc<HttpClient>,
        segments: Vec<Url>,
        next: usize,
        current: Option<ByteStream>,
    }
    let state = State {
        client,
        segments,
        next: 0,
        current: None,
    };
    Box::pin(stream::unfold(state, |mut st| async move {
        loop {
            if let Some(current) = st.current.as_mut() {
                match current.next().await {
                    Some(Ok(bytes)) => return Some((Ok(bytes), st)),
                    Some(Err(e)) => return Some((Err(e), st)),
                    None => st.current = None,
                }
            }
            if st.next >= st.segments.len() {
                return None;
            }
            let url = st.segments[st.next].clone();
            st.next += 1;
            match st.client.fetch(&url, None).await {
                Ok(fetched) => st.current = Some(fetched.stream),
                Err(e) => return Some((Err(e), st)),
            }
        }
    }))
}

fn resolve(base: &Url, reference: &str) -> Result<Url, ProtocolError> {
    base.join(reference).map_err(|e| {
        ProtocolError::UnsupportedResource(format!("invalid URI '{reference}' in manifest: {e}"))
    })
}

fn stream_filename(url: &Url, extension: &str) -> String {
    let last = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("stream");
    let stem = last.rsplit_once('.').map(|(s, _)| s).unwrap_or(last);
    let stem = if stem.is_empty() { "stream" } else { stem };
    format!("{stem}.{extension}")
}

fn stream_probe(url: &Url, content_type: &str, extension: &str) -> ProbeInfo {
    ProbeInfo {
        final_url: url.to_string(),
        status: 200,
        total_size: None,
        range_supported: false,
        etag: None,
        last_modified: None,
        content_type: Some(content_type.to_string()),
        filename: Some(stream_filename(url, extension)),
    }
}

// ---------------------------------------------------------------------------
// HLS
// ---------------------------------------------------------------------------

pub struct HlsAdapter {
    client: Arc<HttpClient>,
}

impl HlsAdapter {
    pub fn new(client: Arc<HttpClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ProtocolAdapter for HlsAdapter {
    fn name(&self) -> &'static str {
        "hls"
    }

    fn supports(&self, url: &Url) -> bool {
        let path = url.path().to_ascii_lowercase();
        path.ends_with(".m3u8") || path.ends_with(".m3u")
    }

    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError> {
        hls_segments(&self.client, url).await?;
        Ok(stream_probe(url, "video/mp2t", "ts"))
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError> {
        if range.is_some() {
            return Err(ProtocolError::UnsupportedResource(
                "HLS streams have no byte ranges".to_string(),
            ));
        }
        let segments = hls_segments(&self.client, url).await?;
        Ok(Fetched {
            status: 200,
            final_url: url.to_string(),
            total_size: None,
            stream: concat_stream(self.client.clone(), segments),
        })
    }
}

async fn hls_segments(client: &Arc<HttpClient>, url: &Url) -> Result<Vec<Url>, ProtocolError> {
    let text = client.fetch_text(url).await?;
    let media_text = if text.contains("#EXT-X-STREAM-INF") {
        let variant = pick_hls_variant(&text, url).ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "HLS master playlist has no playable variant".to_string(),
            )
        })?;
        client.fetch_text(&variant).await?
    } else {
        text
    };
    parse_hls_media(&media_text, url)
}

fn pick_hls_variant(text: &str, base: &Url) -> Option<Url> {
    let mut best: Option<(u64, Url)> = None;
    let mut pending: Option<u64> = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(
                hls_attr(rest, "BANDWIDTH")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0),
            );
        } else if !l.is_empty() && !l.starts_with('#') {
            if let Some(bandwidth) = pending.take() {
                if let Ok(url) = resolve(base, l) {
                    if best.as_ref().map(|(b, _)| bandwidth > *b).unwrap_or(true) {
                        best = Some((bandwidth, url));
                    }
                }
            }
        }
    }
    best.map(|(_, url)| url)
}

fn hls_attr(list: &str, name: &str) -> Option<String> {
    for part in list.split(',') {
        if let Some((key, value)) = part.split_once('=') {
            if key.trim().eq_ignore_ascii_case(name) {
                return Some(value.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

fn parse_hls_media(text: &str, base: &Url) -> Result<Vec<Url>, ProtocolError> {
    if !text.contains("#EXTM3U") {
        return Err(ProtocolError::UnsupportedResource(
            "not an HLS playlist (missing #EXTM3U)".to_string(),
        ));
    }
    if !text.contains("#EXT-X-ENDLIST") {
        return Err(ProtocolError::UnsupportedResource(
            "live HLS playlists (no #EXT-X-ENDLIST) are not supported yet".to_string(),
        ));
    }
    let mut segments = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXT-X-KEY") {
            if !l.contains("METHOD=NONE") {
                return Err(ProtocolError::UnsupportedResource(
                    "encrypted HLS playlists (AES-128 / SAMPLE-AES) are not supported yet"
                        .to_string(),
                ));
            }
            continue;
        }
        if l.starts_with("#EXT-X-BYTERANGE") {
            return Err(ProtocolError::UnsupportedResource(
                "HLS byte-range playlists are not supported yet".to_string(),
            ));
        }
        if l.starts_with('#') {
            continue;
        }
        segments.push(resolve(base, l)?);
    }
    if segments.is_empty() {
        return Err(ProtocolError::UnsupportedResource(
            "HLS playlist contains no media segments".to_string(),
        ));
    }
    Ok(segments)
}

// ---------------------------------------------------------------------------
// MPEG-DASH
// ---------------------------------------------------------------------------

pub struct DashAdapter {
    client: Arc<HttpClient>,
}

impl DashAdapter {
    pub fn new(client: Arc<HttpClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ProtocolAdapter for DashAdapter {
    fn name(&self) -> &'static str {
        "dash"
    }

    fn supports(&self, url: &Url) -> bool {
        url.path().to_ascii_lowercase().ends_with(".mpd")
    }

    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError> {
        dash_segments(&self.client, url).await?;
        Ok(stream_probe(url, "video/mp4", "mp4"))
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Fetched, ProtocolError> {
        if range.is_some() {
            return Err(ProtocolError::UnsupportedResource(
                "DASH streams have no byte ranges".to_string(),
            ));
        }
        let segments = dash_segments(&self.client, url).await?;
        Ok(Fetched {
            status: 200,
            final_url: url.to_string(),
            total_size: None,
            stream: concat_stream(self.client.clone(), segments),
        })
    }
}

async fn dash_segments(client: &Arc<HttpClient>, url: &Url) -> Result<Vec<Url>, ProtocolError> {
    let text = client.fetch_text(url).await?;
    let base = match xml_attr(&text, "BaseURL") {
        Some(base_url) => resolve(url, base_url.trim())?,
        None => url.clone(),
    };
    let representation = pick_dash_representation(&text).ok_or_else(|| {
        ProtocolError::UnsupportedResource("DASH manifest has no Representation".to_string())
    })?;

    let mut segments = Vec::new();
    let rep_id = xml_attr(&representation, "id").unwrap_or_default();
    let bandwidth = xml_attr(&representation, "bandwidth")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    if let Some(template_tag) = find_tag(&representation, "SegmentTemplate") {
        let media = xml_attr(&template_tag, "media").ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "DASH SegmentTemplate has no media template".to_string(),
            )
        })?;
        let start_number = xml_attr(&template_tag, "startNumber")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1);
        if let Some(init) = xml_attr(&template_tag, "initialization") {
            let expanded = expand_template(&init, start_number, &rep_id, bandwidth);
            segments.push(resolve(&base, &expanded)?);
        }
        let count = dash_segment_count(&text, &template_tag)?;
        for number in start_number..start_number + count {
            let expanded = expand_template(&media, number, &rep_id, bandwidth);
            segments.push(resolve(&base, &expanded)?);
        }
    } else if let Some(list_tag) = find_tag(&representation, "SegmentList") {
        for tag in all_tags(&list_tag, "SegmentURL") {
            if let Some(media) = xml_attr(&tag, "media") {
                segments.push(resolve(&base, &media)?);
            }
        }
    } else {
        return Err(ProtocolError::UnsupportedResource(
            "this DASH manifest uses features the built-in adapter does not support yet (only SegmentTemplate and SegmentList are implemented)".to_string(),
        ));
    }

    if segments.is_empty() {
        return Err(ProtocolError::UnsupportedResource(
            "DASH manifest produced no segments".to_string(),
        ));
    }
    Ok(segments)
}

fn pick_dash_representation(text: &str) -> Option<String> {
    let mut best: Option<(u64, usize, usize)> = None;
    for (start, _) in text.match_indices("<Representation") {
        let end = text[start..].find('>')? + start + 1;
        let tag_end = text[start..].find("</Representation>").map(|p| start + p);
        let block_end = match tag_end {
            Some(e) => e,
            None => text[start + 1..].find("<Representation").map(|p| start + 1 + p).unwrap_or(text.len()),
        };
        let bandwidth = xml_attr(&text[start..end], "bandwidth")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let mime = xml_attr(&text[start..end], "mimeType").unwrap_or_default();
        let score = bandwidth + if mime.starts_with("video") { 1 << 40 } else { 0 };
        if best.as_ref().map(|(s, _, _)| score > *s).unwrap_or(true) {
            best = Some((score, start, block_end));
        }
    }
    best.map(|(_, start, end)| text[start..end].to_string())
}

fn dash_segment_count(manifest: &str, template_tag: &str) -> Result<u64, ProtocolError> {
    let duration = xml_attr(template_tag, "duration")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "DASH SegmentTemplate without a segment duration (SegmentTimeline) is not supported yet".to_string(),
            )
        })?;
    let timescale = xml_attr(template_tag, "timescale")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(1.0);
    let seconds = xml_attr(manifest, "mediaPresentationDuration")
        .and_then(|v| parse_iso_duration(&v))
        .ok_or_else(|| {
            ProtocolError::UnsupportedResource(
                "DASH manifest without mediaPresentationDuration is not supported yet".to_string(),
            )
        })?;
    let count = (seconds * timescale / duration).ceil();
    if !(count.is_finite() && count > 0.0) {
        return Err(ProtocolError::UnsupportedResource(
            "DASH manifest has an invalid duration".to_string(),
        ));
    }
    Ok(count as u64)
}

fn parse_iso_duration(value: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut number = String::new();
    let mut in_time = false;
    for c in value.trim().chars() {
        match c {
            'P' => {}
            'T' => in_time = true,
            '0'..='9' | '.' => number.push(c),
            'D' => {
                total += number.parse::<f64>().ok()? * 86_400.0;
                number.clear();
            }
            'H' if in_time => {
                total += number.parse::<f64>().ok()? * 3_600.0;
                number.clear();
            }
            'M' if in_time => {
                total += number.parse::<f64>().ok()? * 60.0;
                number.clear();
            }
            'M' => {
                total += number.parse::<f64>().ok()? * 2_592_000.0;
                number.clear();
            }
            'S' => {
                total += number.parse::<f64>().ok()?;
                number.clear();
            }
            _ => return None,
        }
    }
    Some(total)
}

fn expand_template(template: &str, number: u64, rep_id: &str, bandwidth: u64) -> String {
    let mut out = template
        .replace("$RepresentationID$", rep_id)
        .replace("$Bandwidth$", &bandwidth.to_string())
        .replace("$Number$", &number.to_string());
    loop {
        let Some(start) = out.find("$Number%0") else {
            break;
        };
        let Some(end_rel) = out[start..].find("d$") else {
            break;
        };
        let width: usize = out[start + "$Number%0".len()..start + end_rel]
            .parse()
            .unwrap_or(0);
        let formatted = format!("{number:0width$}");
        out.replace_range(start..start + end_rel + 2, &formatted);
    }
    out
}

fn xml_attr(text: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn find_tag(text: &str, name: &str) -> Option<String> {
    let open = format!("<{name}");
    let start = text.find(&open)?;
    let end = text[start..].find('>')? + start + 1;
    Some(text[start..end].to_string())
}

fn all_tags(text: &str, name: &str) -> Vec<String> {
    let open = format!("<{name}");
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(&open) {
        let start = offset + pos;
        let Some(end_rel) = text[start..].find('>') else {
            break;
        };
        let end = start + end_rel + 1;
        out.push(text[start..end].to_string());
        offset = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hls_media_playlists() {
        let base = Url::parse("https://cdn.example.com/video/playlist.m3u8?token=1").unwrap();
        let text = "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\nseg0.ts\n#EXTINF:2.0,\nseg1.ts\n#EXT-X-ENDLIST\n";
        let segments = parse_hls_media(text, &base).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].as_str(), "https://cdn.example.com/video/seg0.ts");
        assert_eq!(segments[1].as_str(), "https://cdn.example.com/video/seg1.ts");
    }

    #[test]
    fn rejects_live_and_encrypted_playlists_with_a_reason() {
        let base = Url::parse("https://cdn.example.com/live.m3u8").unwrap();
        let live = "#EXTM3U\n#EXTINF:2.0,\nseg0.ts\n";
        let err = parse_hls_media(live, &base).unwrap_err().to_string();
        assert!(err.contains("live HLS"), "{err}");
        let encrypted = format!(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2.0,\nseg0.ts\n#EXT-X-ENDLIST\n"
        );
        let err = parse_hls_media(&encrypted, &base).unwrap_err().to_string();
        assert!(err.contains("encrypted HLS"), "{err}");
        assert!(parse_hls_media("not a playlist", &base).is_err());
    }

    #[test]
    fn picks_the_highest_bandwidth_variant() {
        let base = Url::parse("https://cdn.example.com/master.m3u8").unwrap();
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000,RESOLUTION=426x240\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1280x720\nhigh.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=500000\nmid.m3u8\n";
        let chosen = pick_hls_variant(master, &base).unwrap();
        assert_eq!(chosen.as_str(), "https://cdn.example.com/high.m3u8");
    }

    #[test]
    fn expands_dash_segment_templates() {
        assert_eq!(
            expand_template("seg-$Number%05d$.m4s", 7, "v1", 800),
            "seg-00007.m4s"
        );
        assert_eq!(
            expand_template("$RepresentationID$/$Bandwidth$/$Number$.m4s", 3, "v1", 800),
            "v1/800/3.m4s"
        );
        assert_eq!(parse_iso_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_iso_duration("PT6S"), Some(6.0));
        assert_eq!(parse_iso_duration("nonsense"), None);
    }

    #[test]
    fn parses_dash_manifests_with_segment_template() {
        let manifest = r#"<?xml version="1.0"?><MPD mediaPresentationDuration="PT3S"><Period><AdaptationSet mimeType="video/mp4"><Representation id="low" bandwidth="100"><SegmentTemplate duration="1" timescale="1" startNumber="1" media="low-$Number$.m4s"/></Representation><Representation id="v1" bandwidth="800000"><SegmentTemplate duration="1" timescale="1" startNumber="1" initialization="init.mp4" media="seg-$Number$.m4s"/></Representation></AdaptationSet></Period></MPD>"#;
        let representation = pick_dash_representation(manifest).unwrap();
        assert!(representation.contains("id=\"v1\""), "{representation}");
        let template = find_tag(&representation, "SegmentTemplate").unwrap();
        let media = xml_attr(&template, "media").unwrap();
        assert_eq!(media, "seg-$Number$.m4s");
        assert_eq!(dash_segment_count(manifest, &template).unwrap(), 3);
    }

    #[test]
    fn explains_unsupported_dash_features() {
        let manifest = r#"<MPD mediaPresentationDuration="PT3S"><Representation id="v" bandwidth="1"><SegmentBase/></Representation></MPD>"#;
        let rep = pick_dash_representation(manifest).unwrap();
        assert!(find_tag(&rep, "SegmentTemplate").is_none());
        assert!(find_tag(&rep, "SegmentList").is_none());
    }
}
