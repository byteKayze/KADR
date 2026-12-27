// Pure, conservative policy for explicitly authorized video file links.
// No network, player scraping, manifest extraction, decoding or filesystem I/O.
use std::fmt;

pub const MAX_VIDEO_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 3;
const MAX_URL_BYTES: usize = 8192;
const MAX_HEADER_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveError {
    InvalidUrl,
    AuthorizationRequired,
    RequiresOfficialDownload,
    UnsupportedManifest,
    RedirectDenied,
    HttpStatus,
    NotVideo,
    AttachmentRequired,
    SizeLimit,
    EmptyResponse,
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => "Only an absolute, public HTTPS file URL is accepted.",
            Self::AuthorizationRequired => "Confirm that the file is explicitly available for download.",
            Self::RequiresOfficialDownload => "Use the official Download button or an authorized direct file link.",
            Self::UnsupportedManifest => "Playback manifests and streaming segments are not supported.",
            Self::RedirectDenied => "Redirect refused. Use an authorized HTTPS download link.",
            Self::HttpStatus => "The server did not return a complete successful file response.",
            Self::NotVideo => "The response is not a supported direct video file.",
            Self::AttachmentRequired => "An explicit downloadable file response is required.",
            Self::SizeLimit => "The video exceeds the download size limit.",
            Self::EmptyResponse => "The server returned an empty file.",
        })
    }
}
impl std::error::Error for ResolveError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoKind { Mp4, Webm, Mov, Mkv, Avi }
impl VideoKind {
    pub fn extension(self) -> &'static str {
        match self { Self::Mp4 => "mp4", Self::Webm => "webm", Self::Mov => "mov", Self::Mkv => "mkv", Self::Avi => "avi" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkSource { ExplicitFile, OfficialDownloadButton }

// Keep the credential-bearing URL private; only the transport explicitly
// reads it. Never derive Debug or serialize this struct into telemetry.
pub struct Candidate {
    url: String,
    require_attachment: bool,
    kind: Option<VideoKind>,
    source: LinkSource,
}
impl Candidate {
    pub fn url(&self) -> &str { &self.url }
    pub fn requires_attachment(&self) -> bool { self.require_attachment }
    pub fn source(&self) -> LinkSource { self.source }
}
impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Candidate")
            .field("url", &"<redacted>")
            .field("require_attachment", &self.require_attachment)
            .field("source", &self.source)
            .finish()
    }
}

struct Parsed {
    kinescope: bool,
    player_page: bool,
    kind: Option<VideoKind>,
}

fn hex_byte(b: u8) -> Option<u8> {
    match b { b'0'..=b'9' => Some(b-b'0'), b'a'..=b'f' => Some(b-b'a'+10),
        b'A'..=b'F' => Some(b-b'A'+10), _ => None }
}
fn checked_percent(value: &str, path: bool) -> Result<Vec<u8>, ResolveError> {
    let v = value.as_bytes();
    let mut i = 0;
    let mut buf = Vec::with_capacity(v.len());
    while i < v.len() {
        let c = v[i];
        if c != b'%' { buf.push(c); i += 1; continue; }
        if i+2 >= v.len() { return Err(ResolveError::InvalidUrl); }
        let x = hex_byte(v[i+1]).ok_or(ResolveError::InvalidUrl)?;
        let y = hex_byte(v[i+2]).ok_or(ResolveError::InvalidUrl)?;
        let decoded = x*16+y;
        // Never allow encoded line/control characters or backslash; do
        // not permit an encoded path separator/fragment/percent layer.
        if decoded <= 31 || decoded == 127 || decoded == b'\\' ||
            path && matches!(decoded, b'/' | b'?' | b'#' | b'%') {
            return Err(ResolveError::InvalidUrl);
        }
        buf.push(decoded);
        i += 3;
    }
    Ok(buf)
}

fn suffix_domain(host: &str, suffix: &str) -> bool {
    host == suffix || host.strip_suffix(suffix).is_some_and(|p| p.ends_with('.'))
}
fn kinescope_host(host: &str) -> bool {
    // Official player/docs domains and CDN domain documented by Kinescope.
    ["kinescope.io", "kinescope.ru", "kinescope.com", "kinescopecdn.net"]
        .iter().any(|d| suffix_domain(host, d))
}

fn path_video_kind(last: &str) -> Option<VideoKind> {
    let ext = last.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => Some(VideoKind::Mp4),
        "webm" => Some(VideoKind::Webm),
        "mov" => Some(VideoKind::Mov),
        "mkv" => Some(VideoKind::Mkv),
        "avi" => Some(VideoKind::Avi),
        _ => None,
    }
}

fn manifest_component(component: &str) -> bool {
    // Also reject suffixes before matrix parameters, which might otherwise
    // be interpreted as a known playback manifest by a web server.
    let p = component.split(';').next().unwrap_or("").trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let lower = p.to_ascii_lowercase();
    [".m3u8", ".m3u", ".mpd", ".m4s", ".ts", ".aac", ".ism", ".isml"]
        .iter().any(|ext| lower.ends_with(ext))
}

fn parse_url(input: &str) -> Result<Parsed, ResolveError> {
    // Strict RFC3986 ASCII subset. No whitespace normalization, embedded
    // credentials, nondefault port, fragment, non-ASCII raw host/path or
    // parser ambiguity. Callers must use exactly this validated string.
    if input.len() > MAX_URL_BYTES ||
        !input.bytes().all(|c| c.is_ascii_alphanumeric() ||
            b"-._~:/?@!$&'()*+,;=%".contains(&c)) {
        return Err(ResolveError::InvalidUrl);
    }
    let rest = input.strip_prefix("https://").ok_or(ResolveError::InvalidUrl)?;
    let cut = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..cut];
    let path_query = &rest[cut..];
    if authority.is_empty() || authority.contains(['@', '%']) { return Err(ResolveError::InvalidUrl); }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => return Err(ResolveError::InvalidUrl),
        None => authority,
    }.to_ascii_lowercase();
    // FQDN DNS labels only; refuse literals entirely (including numeric IPv4
    // aliases and bracketed IPv6) and known local-only name spaces.
    if host.len() > 253 || host.parse::<std::net::IpAddr>().is_ok() { return Err(ResolveError::InvalidUrl); }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| {
        l.is_empty() || l.len() > 63 || l.starts_with('-') || l.ends_with('-') ||
        !l.bytes().all(|c| c.is_ascii_alphanumeric() || c==b'-')
    }) { return Err(ResolveError::InvalidUrl); }
    let tail = labels.last().ok_or(ResolveError::InvalidUrl)?;
    if tail.bytes().all(|b| b.is_ascii_digit()) ||
       tail.strip_prefix("0x").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())) ||
       ["localhost", "local", "internal", "home.arpa", "onion", "test", "invalid"]
           .iter().any(|d| suffix_domain(&host, d)) {
        return Err(ResolveError::InvalidUrl);
    }
    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    let decoded_query = checked_percent(query, false)?;
    let checked_query = std::str::from_utf8(&decoded_query).map_err(|_| ResolveError::InvalidUrl)?;
    if checked_query.chars().any(|c| c.is_control()) { return Err(ResolveError::InvalidUrl); }
    let decoded = checked_percent(path, true)?;
    let path = std::str::from_utf8(&decoded).map_err(|_| ResolveError::InvalidUrl)?;
    // Reject percent-encoded Unicode control chars too (e.g. C1).
    if path.chars().any(|c| c.is_control()) { return Err(ResolveError::InvalidUrl); }
    for component in path.split('/') {
        if matches!(component, "." | "..") { return Err(ResolveError::InvalidUrl); }
        if manifest_component(component) { return Err(ResolveError::UnsupportedManifest); }
    }
    let kind = path.rsplit('/').next().and_then(path_video_kind);
    // Exact primary/player hosts publish watch pages at opaque URLs.
    // Even an asserted official-link source must not treat a watch URL as a file.
    let player_page = kind.is_none() && ["kinescope.io", "kinescope.ru", "kinescope.com",
        "www.kinescope.io", "www.kinescope.ru", "www.kinescope.com",
        "player.kinescope.io", "player.kinescope.ru", "player.kinescope.com"]
        .contains(&host.as_str());
    Ok(Parsed { kinescope: kinescope_host(&host), player_page, kind })
}

// Explicit authorized general file links. For Kinescope-owned URLs require
// distinct official-download origin, even for an apparent .mp4 URL. A
// watch page or opaque link never becomes a download by mere consent.
pub fn classify(input: &str, authorized: bool) -> Result<Candidate, ResolveError> {
    let parsed = parse_url(input)?;
    if parsed.kinescope || parsed.kind.is_none() { return Err(ResolveError::RequiresOfficialDownload); }
    if !authorized { return Err(ResolveError::AuthorizationRequired); }
    Ok(Candidate { url: input.to_owned(), require_attachment: false,
        kind: parsed.kind, source: LinkSource::ExplicitFile })
}

// Only call for the actual link copied from an official Download UI by
// the authorized viewer/owner (NOT from browser devtools/player metadata).
// Opaque links are permitted but require attachment and video MIME.
pub fn classify_official_link(input: &str, authorized: bool) -> Result<Candidate, ResolveError> {
    let parsed = parse_url(input)?;
    if parsed.player_page { return Err(ResolveError::RequiresOfficialDownload); }
    if !authorized { return Err(ResolveError::AuthorizationRequired); }
    Ok(Candidate { url: input.to_owned(), require_attachment: true,
        kind: parsed.kind, source: LinkSource::OfficialDownloadButton })
}

fn check_chain(candidate: &Candidate, prior: &[&str], next: &str) -> Result<bool, ResolveError> {
    if prior.len() > MAX_REDIRECTS ||
        (prior.is_empty() && next != candidate.url()) ||
        (!prior.is_empty() && prior[0] != candidate.url()) {
        return Err(ResolveError::RedirectDenied);
    }
    let mut has_kinescope = candidate.require_attachment;
    // A caller-owned request history, not a user-provided list. All URLs
    // must pass the same parser; bounded exact duplicate rejection.
    for (i, url) in prior.iter().enumerate() {
        if *url == next || prior[..i].contains(url) { return Err(ResolveError::RedirectDenied); }
        let parsed = parse_url(url)?;
        if parsed.player_page { return Err(ResolveError::RequiresOfficialDownload); }
        has_kinescope |= parsed.kinescope;
    }
    let parsed = parse_url(next)?;
    if parsed.player_page { return Err(ResolveError::RequiresOfficialDownload); }
    has_kinescope |= parsed.kinescope;
    Ok(has_kinescope)
}

// Call BEFORE requesting a resolved absolute redirect target. Pass prior
// requested URLs (starting with candidate.url()) including current URL,
// and never let the HTTP client follow redirects on its own.
pub fn validate_redirect(candidate: &Candidate, previous_urls: &[&str], next_url: &str) -> Result<(), ResolveError> {
    if previous_urls.is_empty() { return Err(ResolveError::RedirectDenied); }
    check_chain(candidate, previous_urls, next_url).map(|_| ())
}

fn header_token(value: &str) -> Option<&str> {
    // Limit to single ASCII field value. CR/LF, terminal controls and
    // top-level commas are rejected; comma/semicolon inside a valid
    // quoted-string are ordinary filename/parameter data.
    if value.len() > MAX_HEADER_BYTES || !value.is_ascii() ||
        value.bytes().any(|b| b < 32 || b == 127) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut i = 0;
    let token_byte = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let skip_spaces = |at: &mut usize| {
        while bytes.get(*at) == Some(&b' ') { *at += 1; }
    };
    skip_spaces(&mut i);
    let start = i;
    while bytes.get(i).is_some_and(|b| token_byte(*b) || *b == b'/') { i += 1; }
    if i == start { return None; }
    let token = &value[start..i];
    let mut keys: Vec<String> = Vec::new();
    loop {
        skip_spaces(&mut i);
        match bytes.get(i) {
            None => return Some(token),
            Some(b';') => i += 1,
            _ => return None, // including comma outside quotes
        }
        skip_spaces(&mut i);
        let start = i;
        while bytes.get(i).is_some_and(|b| token_byte(*b)) { i += 1; }
        if i == start { return None; }
        let key = value[start..i].to_ascii_lowercase();
        if keys.contains(&key) { return None; }
        keys.push(key);
        skip_spaces(&mut i);
        if bytes.get(i) != Some(&b'=') { return None; }
        i += 1;
        skip_spaces(&mut i);
        if bytes.get(i) == Some(&b'"') {
            i += 1;
            loop {
                match bytes.get(i) {
                    Some(b'"') => { i += 1; break; }
                    Some(b'\\') => {
                        // Quoted pair: the next ASCII visible/space byte is
                        // data, not a delimiter; global CTL gate still applies.
                        i += 1;
                        if bytes.get(i).is_none() { return None; }
                        i += 1;
                    }
                    Some(_) => i += 1,
                    None => return None,
                }
            }
        } else {
            let at = i;
            while bytes.get(i).is_some_and(|b| token_byte(*b)) { i += 1; }
            if i == at { return None; }
        }
        // Next loop only accepts OWS + semicolon or end. In particular
        // text trailing a closing quote cannot be interpreted as a field.
    }
}
fn mime_kind(value: &str) -> Option<VideoKind> {
    match header_token(value)?.to_ascii_lowercase().as_str() {
        "video/mp4" | "video/x-m4v" => Some(VideoKind::Mp4),
        "video/webm" => Some(VideoKind::Webm),
        "video/quicktime" => Some(VideoKind::Mov),
        "video/x-matroska" => Some(VideoKind::Mkv),
        "video/x-msvideo" | "video/avi" | "video/msvideo" => Some(VideoKind::Avi),
        _ => None,
    }
}

// prior contains requests excluding final_url (empty only for no redirect).
// MIME/disposition must be single validated HTTP header values; never pass
// user-supplied response metadata. This does not inspect bytes or prove that
// the video is licensed; transport must enforce stream limits and integrity.
pub fn validate_response(candidate: &Candidate, redirect_urls: &[&str], final_url: &str,
    mime: &str, content_disposition: Option<&str>, status: u16,
    content_length: Option<u64>) -> Result<VideoKind, ResolveError> {
    let attachment_by_chain = check_chain(candidate, redirect_urls, final_url)?;
    let parsed = parse_url(final_url)?;
    if status != 200 { return Err(ResolveError::HttpStatus); }
    if content_length == Some(0) { return Err(ResolveError::EmptyResponse); }
    if content_length.is_some_and(|n| n > MAX_VIDEO_BYTES) { return Err(ResolveError::SizeLimit); }
    let kind = mime_kind(mime).ok_or(ResolveError::NotVideo)?;
    if candidate.kind.is_some_and(|k| k != kind) || parsed.kind.is_some_and(|k| k != kind) {
        return Err(ResolveError::NotVideo);
    }
    let attachment = match content_disposition {
        Some(v) => header_token(v).ok_or(ResolveError::AttachmentRequired)?.eq_ignore_ascii_case("attachment"),
        None => false,
    };
    if (attachment_by_chain || parsed.kind.is_none()) && !attachment {
        return Err(ResolveError::AttachmentRequired);
    }
    Ok(kind)
}
#[cfg(test)]
mod tests {
    use super::*;
    const DIRECT: &str = "https://media.example.com/video.mp4?secret=synthetic";
    const PAGE: &str = "https://kinescope.io/opaque-watch-id";
    const OFFICIAL: &str = "https://cdn.kinescope.io/opaque-download?grant=synthetic";
    #[test]
    fn denies_unauthorized_and_watch_pages() {
        assert_eq!(classify(DIRECT, false).unwrap_err(), ResolveError::AuthorizationRequired);
        assert_eq!(classify(PAGE, true).unwrap_err(), ResolveError::RequiresOfficialDownload);
        assert_eq!(classify_official_link(PAGE,true).unwrap_err(),ResolveError::RequiresOfficialDownload);
        assert_eq!(classify("https://player.kinescope.ru/watch-id", true).unwrap_err(), ResolveError::RequiresOfficialDownload);
        assert_eq!(classify("https://media.example.com/opaque", true).unwrap_err(), ResolveError::RequiresOfficialDownload);
    }
    #[test]
    fn strict_url_authority_and_encoded_controls() {
        for s in [
            "http://media.example.com/a.mp4", "https://user:pass@media.example.com/a.mp4",
            "https://media.example.com:8443/a.mp4", "https://media.example.com:0443/a.mp4",
            "https://127.0.0.1/a.mp4", "https://0177.0.0.1/a.mp4",
            "https://0x7f000001/a.mp4", "https://[::1]/a.mp4",
            "https://metadata.google.internal/a.mp4", "https://x.localhost/a.mp4",
            "https://media.example.com./a.mp4", "https://media..example.com/a.mp4",
            "https://media.example.com\\@evil.example/a.mp4", "https://%65xample.com/a.mp4",
            "https://media.example.com/a.mp4#frag", "https://media.example.com/a.mp4?x=%ZZ",
            "https://media.example.com/a.mp4?x=%0d%0aevil", "https://media.example.com/a.mp4?x=%c2%85", "https://media.example.com/a.mp4\r\nX",
            "https://media.example.com/%2e%2e/a.mp4", "https://media.example.com/%2fhidden/a.mp4",
            "https://media.example.com/%252e/a.mp4", "https://media.example.com/a%5c.mp4",
            "https://media.example.com/a.mp4?x=raw space", "https://\u{043f}\u{0440}\u{0438}\u{043c}\u{0435}\u{0440}.\u{0440}\u{0444}/a.mp4",
        ] {
            assert!(classify(s, true).is_err(), "unsafe fixture accepted: {s}");
            assert!(classify_official_link(s, true).is_err(), "unsafe official fixture accepted: {s}");
        }
    }
    #[test]
    fn deny_stream_manifests_and_segments_even_if_official() {
        for p in ["a.m3u8","a.MPD","a%2em3u8","hls/a.m3u8/other.mp4","segment.m4s","chunk.ts","a.m3u8%20"] {
            let u = format!("https://media.example.com/{p}");
            assert_eq!(classify(&u, true).unwrap_err(), ResolveError::UnsupportedManifest);
            assert_eq!(classify_official_link(&u,true).unwrap_err(), ResolveError::UnsupportedManifest);
        }
    }
    #[test]
    fn authorization_and_kinescope_attachment_are_not_inferred() {
        let c = classify(DIRECT,true).unwrap();
        assert_eq!(c.url(), DIRECT);
        assert!(!c.requires_attachment());
        assert_eq!(classify_official_link(OFFICIAL,false).unwrap_err(),ResolveError::AuthorizationRequired);
        let c = classify_official_link(OFFICIAL,true).unwrap();
        assert!(c.requires_attachment());
        assert!(validate_response(&c,&[],OFFICIAL,"video/mp4",None,200,Some(12)).is_err());
        assert!(validate_response(&c,&[],OFFICIAL,"video/mp4",Some("attachment; broken"),200,Some(12)).is_err());
        assert_eq!(validate_response(&c,&[],OFFICIAL,"video/mp4",Some("attachment; filename=video.mp4"),200,Some(12)),Ok(VideoKind::Mp4));
        assert_eq!(classify("https://media.kinescope.io/file.mp4",true).unwrap_err(),ResolveError::RequiresOfficialDownload);
        let c=classify_official_link("https://media.kinescope.io/file.mp4",true).unwrap();
        assert_eq!(classify("https://kinescopecdn.net/file.mp4",true).unwrap_err(),ResolveError::RequiresOfficialDownload);
        assert!(c.requires_attachment());
        let c=classify("https://kinescope.io.evil.example.com/file.mp4",true).unwrap();
        assert!(!c.requires_attachment());
    }
    #[test]
    fn content_type_and_direct_extension_must_match() {
        let c=classify(DIRECT,true).unwrap();
        for mime in ["text/html","application/json","application/octet-stream","audio/mp4","application/vnd.apple.mpegurl","application/dash+xml","video/webm","video/mp4, text/html","video/mp4;\r\nX: y"] {
            assert!(validate_response(&c,&[],DIRECT,mime,None,200,Some(12)).is_err(),"accepted {mime}");
        }
        assert_eq!(validate_response(&c,&[],DIRECT,"Video/MP4",None,200,None),Ok(VideoKind::Mp4));
        assert!(validate_response(&c,&[],DIRECT,"video/mp4",None,206,Some(12)).is_err());
        assert!(validate_response(&c,&[],DIRECT,"video/mp4",None,200,Some(0)).is_err());
        assert!(validate_response(&c,&[],DIRECT,"video/mp4",None,200,Some(MAX_VIDEO_BYTES+1)).is_err());
    }
    #[test]
    fn validate_redirect_before_request_and_persist_attachment_requirement() {
        let c=classify(DIRECT,true).unwrap();
        let k="https://cdn.kinescope.com/opaque";
        let f="https://external.example.com/file.mp4";
        assert!(validate_redirect(&c,&[DIRECT],k).is_ok());
        assert!(validate_redirect(&c,&[DIRECT,k],f).is_ok());
        assert!(validate_response(&c,&[DIRECT,k],f,"video/mp4",None,200,Some(12)).is_err());
        assert_eq!(validate_response(&c,&[DIRECT,k],f,"video/mp4",Some("attachment"),200,Some(12)),Ok(VideoKind::Mp4));
        assert!(validate_redirect(&c,&[DIRECT],"https://127.0.0.1/x.mp4").is_err());
        assert!(validate_redirect(&c,&[DIRECT],"https://external.example.com/a.m3u8").is_err());
        assert!(validate_redirect(&c,&[DIRECT],DIRECT).is_err());
        assert!(validate_redirect(&c,&[DIRECT,k,f,"https://external.example.com/z.mp4"],"https://other.example.com/u.mp4").is_err());
        assert!(validate_response(&c,&[k],f,"video/mp4",None,200,None).is_err());
        assert!(validate_response(&c,&[],f,"video/mp4",None,200,None).is_err());
        let opaque="https://external.example.com/opaque?grant=synthetic";
        assert!(validate_response(&c,&[DIRECT],opaque,"video/mp4",None,200,None).is_err());
        assert_eq!(validate_response(&c,&[DIRECT],opaque,"video/mp4",Some("attachment"),200,None),Ok(VideoKind::Mp4));
    }
    #[test]
    fn diagnostics_never_print_signed_queries() {
        let c=classify(DIRECT,true).unwrap();
        assert!(!format!("{c:?}").contains("synthetic"));
        for e in [classify("https://u:synthetic@media.example.com/a.mp4",true).unwrap_err(),classify(DIRECT,false).unwrap_err()] {
            assert!(!format!("{e:?} {e}").contains("synthetic"));
        }
    }
    #[test]
    fn valid_quoted_attachment_filename_and_strict_header_boundaries() {
        let c = classify_official_link(OFFICIAL, true).unwrap();
        for disposition in [
            r#"attachment; filename="part 1, final.mp4""#,
            r#"attachment; filename="part; final.mp4""#,
            r#"attachment; filename="a,b;c\"d\\e.mp4"; filename*=UTF-8''a.mp4"#,
            "Attachment ; filename=movie.mp4",
        ] {
            assert_eq!(validate_response(&c,&[],OFFICIAL,"video/mp4",Some(disposition),200,Some(12)),Ok(VideoKind::Mp4));
        }
        for disposition in [
            r#"attachment; filename="part 1, final.mp4", inline"#,
            r#"attachment; filename="unclosed.mp4"#,
            r#"attachment; filename="unclosed\""#,
            r#"attachment; filename="valid.mp4" junk"#,
            r#"attachment; filename="a.mp4"; FILENAME=b.mp4"#,
            "attachment, inline", "attachment; broken", "attachment; filename=",
            "attachment; filename=\"a\r\nb.mp4\"",
            "attachment; filename=\"a\x1bb.mp4\"",
            "attachment; filename=\"a\x7fb.mp4\"",
        ] {
            assert!(validate_response(&c,&[],OFFICIAL,"video/mp4",Some(disposition),200,Some(12)).is_err(), "malformed fixture accepted");
        }
        assert!(validate_response(&c,&[],OFFICIAL,"video/mp4, text/html",Some("attachment"),200,Some(12)).is_err());
    }

}
