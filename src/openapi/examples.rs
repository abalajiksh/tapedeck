//! An example for every value in the document, filled in after the derive.
//!
//! utoipa writes an `example` only where a type says `#[schema(example = …)]`
//! or a parameter says `#[param(example = …)]`, and those always win: this
//! pass never touches a schema that has one. Everywhere else it works one out
//! from what the schema already says — an `enum`'s first value, a `format`,
//! a `pattern` that lists its alternatives, the bounds — and, for the rest,
//! from the field's name, in Tapedeck's own vocabulary: an `artist` is an
//! artist, a `*_at` is a Unix timestamp, a `*_mbid` is a UUID.
//!
//! Done here rather than as ~3,000 `#[schema(example)]` attributes so that a
//! field added tomorrow ships with an example too. The cost is that a name
//! can mislead; a field whose generated example is wrong for it gets its own
//! `#[schema(example = …)]`, which this pass then leaves alone.
//!
//! Examples go on the leaves (strings, numbers, booleans, arrays of those),
//! not on objects. Tools compose an object's example from its properties, and
//! an object-level example would be a second copy to keep in step. The
//! exceptions are written by hand on the types themselves.
//!
//! The result is checked against its own schemas by
//! `every_example_matches_its_schema` in `openapi.rs`.

use serde_json::{json, Map, Value};
use utoipa::openapi::{
    path::Parameter,
    schema::{AdditionalProperties, ArrayItems, Schema},
    Content, OpenApi, RefOr,
};

/// A Unix timestamp to use for every "when": 2026-12-12 07:25:16 UTC.
const WHEN: i64 = 1_765_520_716;

/// Fill in an example wherever the document has none.
///
/// Walks utoipa's own types and writes into them. Each leaf is read as JSON,
/// because that is the shape the rules below are written against, but the
/// document is never rebuilt from JSON: utoipa's types do not all read back
/// from what they write.
pub(super) fn fill(doc: &mut OpenApi) {
    if let Some(components) = doc.components.as_mut() {
        for (owner, schema) in components.schemas.iter_mut() {
            ref_or(schema, None, &Ctx { owner, desc: None });
        }
    }
    for item in doc.paths.paths.values_mut() {
        parameters(item.parameters.as_mut());
        for op in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.patch,
            &mut item.head,
            &mut item.options,
            &mut item.trace,
        ]
        .into_iter()
        .flatten()
        {
            parameters(op.parameters.as_mut());
            if let Some(body) = op.request_body.as_mut() {
                contents(body.content.values_mut());
            }
            for response in op.responses.responses.values_mut() {
                if let RefOr::T(response) = response {
                    contents(response.content.values_mut());
                }
            }
        }
    }
}

fn parameters(params: Option<&mut Vec<Parameter>>) {
    for p in params.into_iter().flatten() {
        // `Parameter::example` is private; its serialised form is not.
        let written = serde_json::to_value(&*p)
            .is_ok_and(|v| v.get("example").is_some() || v.get("examples").is_some());
        if written {
            continue;
        }
        let name = p.name.clone();
        if let Some(schema) = p.schema.as_mut() {
            ref_or(schema, Some(&name), &Ctx::NONE);
        }
    }
}

fn contents<'a>(media: impl Iterator<Item = &'a mut Content>) {
    for m in media {
        if m.example.is_some() || !m.examples.is_empty() {
            continue;
        }
        if let Some(schema) = m.schema.as_mut() {
            ref_or(schema, None, &Ctx::NONE);
        }
    }
}

/// Where a schema sits, beyond its own name: the component it belongs to,
/// and for an array's items the array's description, which says what the
/// items are when the items themselves say nothing.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    owner: &'a str,
    desc: Option<&'a str>,
}

impl Ctx<'_> {
    const NONE: Ctx<'static> = Ctx { owner: "", desc: None };
}

fn ref_or(schema: &mut RefOr<Schema>, name: Option<&str>, ctx: &Ctx) {
    if let RefOr::T(schema) = schema {
        schema_examples(schema, name, ctx);
    }
}

/// Walk one schema, children first, and give each leaf an example.
// `example` is what utoipa itself writes for `#[schema(example = …)]`, so the
// generated ones use it too, deprecated in OpenAPI 3.1 or not.
#[allow(deprecated)]
fn schema_examples(schema: &mut Schema, name: Option<&str>, ctx: &Ctx) {
    match schema {
        Schema::Object(o) => {
            for (prop, s) in o.properties.iter_mut() {
                ref_or(s, Some(prop), &Ctx { owner: ctx.owner, desc: None });
            }
            if let Some(AdditionalProperties::RefOr(r)) = o.additional_properties.as_deref_mut() {
                ref_or(r, name, ctx);
            }
            if o.example.is_none() && o.examples.is_empty() {
                o.example = leaf_example(&*o, name, ctx);
            }
        }
        Schema::Array(a) => {
            if let ArrayItems::RefOrSchema(items) = &mut a.items {
                let one = name.map(item_name);
                let desc = a.description.as_deref().or(ctx.desc);
                ref_or(items, one.as_deref(), &Ctx { owner: ctx.owner, desc });
            }
            if a.example.is_none() && a.examples.is_empty() {
                a.example = leaf_example(&*a, name, ctx);
            }
        }
        Schema::OneOf(x) => x.items.iter_mut().for_each(|i| ref_or(i, name, ctx)),
        Schema::AnyOf(x) => x.items.iter_mut().for_each(|i| ref_or(i, name, ctx)),
        Schema::AllOf(x) => x.items.iter_mut().for_each(|i| ref_or(i, name, ctx)),
        _ => {}
    }
}

fn leaf_example<T: serde::Serialize>(schema: &T, name: Option<&str>, ctx: &Ctx) -> Option<Value> {
    let v = serde_json::to_value(schema).ok()?;
    example_for(v.as_object()?, name, ctx)
}

/// The name an array's items go by: `artists` → `artist`.
fn item_name(name: &str) -> String {
    match name.strip_suffix("ies") {
        Some(stem) => format!("{stem}y"),
        None => name.strip_suffix('s').unwrap_or(name).to_string(),
    }
}

/// The type a value takes: the first that is not `null`.
fn primary_type(obj: &Map<String, Value>) -> Option<&str> {
    match obj.get("type")? {
        Value::String(t) => Some(t.as_str()),
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        _ => None,
    }
}

fn example_for(obj: &Map<String, Value>, name: Option<&str>, ctx: &Ctx) -> Option<Value> {
    if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        return values.iter().find(|v| !v.is_null()).cloned();
    }
    let name = name.map(str::to_ascii_lowercase);
    let name = name.as_deref().unwrap_or("");
    match primary_type(obj)? {
        "string" => string_example(obj, name, ctx).map(Value::String),
        "integer" => Some(json!(clamp_int(obj, int_for(name)))),
        "number" => Some(json!(clamp_num(obj, num_for(name)))),
        "boolean" => Some(json!(bool_for(name))),
        // An array of leaves shows one; an array of objects is shown by the
        // object's own properties.
        "array" => obj.get("items").and_then(|i| i.get("example")).map(|e| {
            let min = obj.get("minItems").and_then(Value::as_u64).unwrap_or(1).max(1);
            Value::Array(std::iter::repeat_n(e.clone(), min as usize).collect())
        }),
        _ => None,
    }
}

fn string_example(obj: &Map<String, Value>, name: &str, ctx: &Ctx) -> Option<String> {
    let format = obj.get("format").and_then(Value::as_str);
    let mut s = match format {
        Some("date-time") => "2026-12-12T07:25:16Z".to_string(),
        Some("date") => "2026-12-12".to_string(),
        Some("uuid") => uuid_for(name).to_string(),
        Some("uri") | Some("url") => "https://example.org/".to_string(),
        Some("email") => "alex@example.org".to_string(),
        Some("password") => "correct horse battery staple".to_string(),
        // Bytes have no useful example in a document.
        Some("binary") | Some("byte") => return None,
        _ => {
            let desc = obj.get("description").and_then(Value::as_str).or(ctx.desc);
            string_for(name, desc.unwrap_or(""), ctx.owner)
        }
    };
    if let Some(pattern) = obj.get("pattern").and_then(Value::as_str) {
        s = fit_pattern(pattern, s)?;
    }
    let chars = s.chars().count() as u64;
    if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
        if chars > max {
            s = s.chars().take(max as usize).collect();
        }
    }
    if let Some(min) = obj.get("minLength").and_then(Value::as_u64) {
        if (s.chars().count() as u64) < min {
            return None;
        }
    }
    Some(s)
}

/// An example that satisfies a pattern, for the patterns this API uses.
/// Anything else gets no example rather than a wrong one.
fn fit_pattern(pattern: &str, candidate: String) -> Option<String> {
    // `^(a|b|c)$` and `^(a|b|c)?$`: an enum spelled as a pattern.
    for (open, close) in [("^(", ")$"), ("^(", ")?$")] {
        if let Some(body) = pattern.strip_prefix(open).and_then(|p| p.strip_suffix(close)) {
            if body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '|') {
                return body.split('|').next().map(str::to_string);
            }
        }
    }
    let url = || "https://example.org/".to_string();
    match pattern {
        r"\S" => (!candidate.trim().is_empty()).then_some(candidate),
        r"^2\.0$" => Some("2.0".into()),
        r"^https?://" | r"^\s*$|^\s*https?://" | r"^\s*$|^\s*(https?://|/)" => {
            Some(if candidate.starts_with("http://") || candidate.starts_with("https://") {
                candidate
            } else {
                url()
            })
        }
        r"^[A-Za-z][A-Za-z0-9+.-]*:[!$-~]+$" | r#"^[A-Za-z][A-Za-z0-9+.-]*:[!"$-~]+$"# => {
            Some("https://client.example/callback".into())
        }
        p if p.contains('@') => Some("alex@example.org".into()),
        _ => None,
    }
}

fn uuid_for(name: &str) -> &'static str {
    if name.contains("release_group") {
        "4b2a9e17-6c3d-4f8a-b1e5-7d0c9f3a2e64"
    } else if name.contains("release") || name.contains("caa") {
        "2c7d5e1f-0a4b-4c8e-9f3d-6b1a8e2c7d50"
    } else if name.contains("artist") {
        "9e3f1a2b-7c5d-4e8f-a0b1-3c4d5e6f7a8b"
    } else if name.contains("work") {
        "6d8e0f1a-2b3c-4d5e-8f9a-0b1c2d3e4f5a"
    } else {
        "1c5f3e4a-8b2d-4f6e-9a7c-3d2b1e0f9a8b"
    }
}

/// A string for a field, by its name, and failing that by what its
/// description says it holds.
fn string_for(name: &str, description: &str, owner: &str) -> String {
    if name == "name" {
        return name_in(owner).to_string();
    }
    let exact = match name {
        "artist"
        | "artist_name"
        | "album_artist"
        | "artist_credit"
        | "artist_display"
        | "previous_artist_credit"
        | "album_filed_under"
        | "top_artist"
        | "primary"
        | "release_artist_name"
        | "artist_names" => Some("Nina Simone"),
        "composer" | "composers" => Some("Johann Sebastian Bach"),
        "conductor" => Some("Claudio Abbado"),
        "orchestra" | "ensemble" => Some("Berliner Philharmoniker"),
        "performer" | "soloist" => Some("Glenn Gould"),
        "work" => Some("Goldberg Variations, BWV 988"),
        "title" | "track" | "track_name" | "recording" | "song" | "top_track" => {
            Some("Feeling Good")
        }
        "album" | "album_name" | "release" | "release_name" | "top_album" => {
            Some("I Put a Spell on You")
        }
        "name" => Some("Desk setup"),
        "label" => Some("Living room"),
        "username" | "user_name" | "from_username" | "user" | "owner" | "login" => Some("alex"),
        "display_name" | "from_display_name" => Some("Alex"),
        "email" => Some("alex@example.org"),
        "password" | "new_password" | "current_password" | "old_password" => {
            Some("correct horse battery staple")
        }
        "token" | "access_token" | "refresh_token" | "api_token" | "bearer" => {
            Some("td_8c1f0e6b2a9d4e7f3a5b")
        }
        "client_id" => Some("tapedeck-android"),
        "client_name" | "submission_client" | "client" => Some("Tapedeck Android"),
        "client_secret" | "secret" => Some("3f9c2a7b5e1d4c8a"),
        "redirect_uri" | "callback" => Some("https://client.example/callback"),
        "scope" => Some("read"),
        "scopes" => Some("read write"),
        "kind" | "type" => Some("album"),
        "status" | "state" | "outcome" => Some("ok"),
        "source" | "provider" | "service" => Some("navidrome"),
        "source_name" => Some("Navidrome"),
        "source_id" | "previous_source_id" => Some("navidrome-6b1c2e9f"),
        "key" | "track_key" => Some("nina simone|feeling good"),
        "entity" | "entity_key" => Some("artist:Nina Simone"),
        "note" | "notes" | "body_md" | "body" | "text" | "markdown" | "comment" | "caption"
        | "excerpt" => Some("Played this one on the new amp — warmer than I remembered."),
        "bio" | "description" | "summary" => {
            Some("Listens from the record shelf and the streamer, since 2019.")
        }
        "error" | "message" | "detail" | "error_description" => {
            Some("Something went wrong; the server log has the cause.")
        }
        "why" | "reason" | "because" | "hint" => Some("Nothing new since the last run."),
        "language" => Some("English/Other"),
        "genre" | "genres" | "tag" | "tags" => Some("vocal jazz"),
        "codec" | "delivery_codec" | "format" | "format_type" => Some("FLAC"),
        "container" => Some("flac"),
        "mime" | "mime_type" | "content_type" => Some("image/jpeg"),
        "country" => Some("DE"),
        "city" => Some("Berlin"),
        "timezone" | "tz" | "time_zone" | "zone" => Some("Europe/Berlin"),
        "date" | "day" | "today" => Some("2026-12-12"),
        "month" | "period" => Some("2026-12"),
        "week" => Some("2026-W50"),
        "year" => Some("2026"),
        "range" => Some("month"),
        "version" | "server_version" => Some(env!("CARGO_PKG_VERSION")),
        "submission_client_version" => Some("1.4.0"),
        "path" | "file" | "filename" | "file_name" => {
            Some("Nina Simone/I Put a Spell on You/01 Feeling Good.flac")
        }
        "q" | "query" | "search" | "term" => Some("simone"),
        "code" | "user_code" => Some("WDJB-MJHT"),
        "device_code" => Some("4f1c2a9e7b3d5c8e"),
        "colour" | "color" => Some("#a18430"),
        "chain" | "chain_name" | "variant_name" | "variant" => Some("Desk: DAC into headphone amp"),
        "device" | "device_name" | "interface" | "output" | "player" => {
            Some("Living room streamer")
        }
        "brand" | "company" | "manufacturer" | "maker" => Some("Acme Audio"),
        "model" => Some("DAC-1"),
        "gear" | "equipment" => Some("Acme Audio DAC-1"),
        "role" => Some("member"),
        "visibility" => Some("private"),
        "unit" => Some("hours"),
        "side" => Some("A"),
        "location" => Some("Living room shelf"),
        "edition" => Some("2016 reissue"),
        "acquired_from" => Some("Local record shop"),
        "acquired_as" => Some("gift"),
        "listening_context" | "context" => Some("Late night, headphones"),
        "transcode_reason" => Some("The client asked for a lower bitrate."),
        "isrc" => Some("USRC17607839"),
        "barcode" | "upc" | "ean" => Some("5012345678900"),
        "catalog_number" | "catno" => Some("ABC-1234"),
        "sub" | "subject" => Some("user:1"),
        "identifier" | "acct" => Some("acct:alex@deck.example"),
        "origin" | "instance" | "domain" | "host" => Some("https://deck.example"),
        "plain" | "lyrics" | "words" => Some("First line of the song\nSecond line of the song"),
        "synced" => Some("[00:12.00] First line of the song\n[00:16.50] Second line of the song"),
        "icon" => Some("chart"),
        _ => None,
    };
    if let Some(s) = exact.or_else(|| more_names(name)) {
        return s.to_string();
    }
    if let Some(s) = from_description(description) {
        return s;
    }
    if name.contains("sink") {
        return "lastfm".to_string();
    }
    if name.ends_with("_endpoint") || name == "verification_uri" {
        return "https://deck.example/oauth/token".to_string();
    }
    if name.contains("mbid") || name == "uuid" || name.ends_with("_uuid") {
        return uuid_for(name).to_string();
    }
    if name.ends_with("_url") || name == "url" || name == "href" || name == "link" {
        return if ["artwork", "avatar", "image", "cover", "logo", "thumb", "picture"]
            .iter()
            .any(|w| name.contains(w))
        {
            "https://example.org/cover.jpg".to_string()
        } else {
            "https://example.org/".to_string()
        };
    }
    if matches!(name, "homepage" | "website" | "resource" | "image" | "logo" | "avatar") {
        return "https://example.org/".to_string();
    }
    if name.ends_with("_id") || name == "id" {
        return "4f1c2a9e".to_string();
    }
    if name.ends_with("_at") || name.ends_with("_date") {
        return "2026-12-12T07:25:16Z".to_string();
    }
    if name.ends_with("_name") {
        return "Desk setup".to_string();
    }
    humanise(name)
}

/// Names the first table does not cover: OAuth metadata, the radio, and the
/// odd field that only one schema has.
fn more_names(name: &str) -> Option<&'static str> {
    Some(match name {
        "issuer" => "https://deck.example",
        "response_types_supported" | "response_type" => "code",
        "grant_types_supported" | "grant_type" => "authorization_code",
        "code_challenge_methods_supported" | "code_challenge_method" => "S256",
        "token_endpoint_auth_methods_supported" | "token_endpoint_auth_method" => "none",
        "bearer_methods_supported" => "header",
        "scopes_supported" => "listening:read",
        // RFC 7636's own example pair.
        "code_challenge" => "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
        "code_verifier" => "dBjftJeZ4CVP-mJ92K9XIkkgUVhbGsNLZkVPYfyVEao",
        "api_key" => "3f9c2a7b5e1d4c8a",
        "account" | "handle" | "who" | "winner" | "started_by" | "member_of" => "alex",
        "contact" => "admin@example.org",
        "actor" | "actor_uri" => "https://deck.example/users/alex",
        "last_error" => "Connection refused",
        "server" => "Living room Jellyfin",
        "body_html" => "<p>Played this one on the new amp.</p>",
        "svg" | "background" => "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        "platform" => "Android",
        "protocol" => "https",
        "theme" => "dark",
        "accent" => "#a18430",
        "equipment_type" | "device_type" => "dac",
        "server_type" | "source_kind" | "queue_source" => "navidrome",
        "source_label" | "remote_label" => "Music",
        "source_quality" => "FLAC 16/44.1",
        "credited" | "credit" | "alias" => "Nina Simone",
        "band" | "fm" => "fm",
        "dab" => "5C",
        "dial" => "95.8",
        "broadcaster" => "Radio Example",
        "scale" | "rating_scale" => "stars5",
        "scale_label" => "Five stars",
        "verdict" | "preview" | "blurb" | "notice" | "stat" => {
            "Last played 14 months ago, and back in rotation this week."
        }
        "media_player" => "Example Player",
        "media_player_version" => "1.0",
        "music_service" => "spotify.com",
        "jsonrpc" => "2.0",
        "method" => "tools/call",
        "tool" => "listening_stats",
        "libraries_allow" | "libraries_block" => "Music",
        "devices_allow" | "devices_block" => "Living room streamer",
        "note_excerpt" => "Played this one on the new amp.",
        "synced_text" => "First line of the song",
        "target_key" => "nina simone|feeling good",
        "top_day" => "2026-12-12",
        "top_chain" | "other_gear" => "Desk: DAC into headphone amp",
        "window" => "six months",
        "metric" | "granularity" => "plays",
        "region" => "DE",
        "product" => "DAC-1",
        "end_reason" => "finished",
        "artwork" => "https://example.org/cover.jpg",
        "deck" => "Alex",
        "database" => "ok",
        "args" => "{}",
        "raw" => "RT: Nina Simone - Feeling Good",
        "guest" | "member" => "alex",
        "milestone" => "Your 10,000th listen",
        _ => return None,
    })
}

/// A `name`, by the schema it is the name of: a genre's name is a genre.
fn name_in(owner: &str) -> &'static str {
    let o = owner.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| o.contains(w));
    if has(&["genre", "tag"]) {
        "vocal jazz"
    } else if has(&["artist", "performer", "composer"]) {
        "Nina Simone"
    } else if has(&["album", "release", "record", "pressing"]) {
        "I Put a Spell on You"
    } else if has(&["track", "song"]) {
        "Feeling Good"
    } else if has(&["chain", "variant"]) {
        "Desk: DAC into headphone amp"
    } else if has(&["equipment", "gear", "component"]) {
        "Acme Audio DAC-1"
    } else if has(&["token", "mcp", "connection", "client", "pair"]) {
        "Phone"
    } else if has(&["station", "preset", "radio"]) {
        "Radio Example"
    } else if has(&["playlist", "mix"]) {
        "Late night"
    } else if has(&["crate", "collection", "shelf"]) {
        "Sunday records"
    } else if has(&["source", "server", "library"]) {
        "Navidrome"
    } else if has(&["device", "output", "box"]) {
        "Living room streamer"
    } else if has(&["session", "sitting", "spool"]) {
        "Sunday morning"
    } else if has(&["user", "member", "profile", "deck"]) {
        "alex"
    } else if has(&["room", "location"]) {
        "Living room"
    } else if has(&["period", "report"]) {
        "December 2026"
    } else {
        "Desk setup"
    }
}

/// What a field's description gives away about its values: a format, an
/// example in parentheses, or a list of the values it takes.
fn from_description(d: &str) -> Option<String> {
    if d.contains("YYYY-MM-DD") {
        return Some("2026-12-12".into());
    }
    if d.contains("YYYY-MM") {
        return Some("2026-12".into());
    }
    if d.contains("hex colour") || d.contains("hex color") {
        return Some("#a18430".into());
    }
    // `(`95.8`)` or `e.g. `95.8``: an example, given as one.
    for marker in ["(`", "e.g. `", "such as `", "like `"] {
        if let Some(rest) = d.split_once(marker).map(|(_, r)| r) {
            if let Some((token, _)) = rest.split_once('`') {
                if !token.is_empty() && token.len() <= 40 {
                    return Some(token.to_string());
                }
            }
        }
    }
    // "`light`, `dark` or `system`": the values, listed. Only when the first
    // two backticked words sit side by side, so a sentence that merely names
    // another field is not read as a list.
    let mut parts = d.split('`').skip(1);
    let (first, between) = (parts.next(), parts.next());
    let listed = matches!(between, Some(", " | " or " | " and " | ", or " | " / " | "/"))
        && parts.next().is_some();
    if let Some(first) = first.filter(|f| listed && !f.is_empty() && !f.contains(' ')) {
        return Some(first.to_string());
    }
    let lower = d.to_ascii_lowercase();
    if lower.contains("username") {
        Some("alex".into())
    } else if lower.contains("display name") {
        Some("Alex".into())
    } else {
        None
    }
}

/// `acquired_from` → `Acquired from`, for a field nothing above names.
fn humanise(name: &str) -> String {
    let words = name.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "text".to_string(),
    }
}

fn int_for(name: &str) -> i64 {
    let when = |n: &str| {
        n == "timestamp"
            || n.ends_with("_at")
            || n.ends_with("_ts")
            || matches!(
                n,
                "at" | "ts"
                    | "time"
                    | "when"
                    | "since"
                    | "from"
                    | "start"
                    | "started"
                    | "first"
                    | "last"
                    | "last_played"
                    | "last_seen"
                    | "listened_at"
                    | "expires"
                    | "expiry"
                    | "after"
                    | "before"
            )
    };
    let later = |n: &str| matches!(n, "to" | "until" | "end" | "ended" | "ends");
    let when = |n: &str| {
        when(n)
            || ["_from", "_until", "_since", "_before", "_after", "_seen"]
                .iter()
                .any(|s| n.ends_with(s))
    };
    match name {
        n if later(n) || n == "ended_at" || n == "ends_at" => WHEN + 3_600,
        n if when(n) => WHEN,
        "id" => 42,
        "user_id" | "owner_id" => 1,
        "chain_id" | "default_chain_id" => 3,
        "caa_id" => 34_212_516,
        "discogs_id" => 1_234_567,
        n if n.ends_with("_id") || n == "source_ref" => 7,
        n if n.ends_with("_ms") => 245_000,
        "duration" | "length" | "seconds" | "secs" | "elapsed" | "listened" => 245,
        "gap_seconds" | "gap" => 1_800,
        n if n.ends_with("_seconds") || n.ends_with("_secs") => 245,
        "year" | "years" | "first_year" | "last_year" => 1965,
        "month" => 12,
        "day" => 12,
        "hour" => 21,
        "week" => 50,
        "days" => 30,
        "hours" => 12,
        "minutes" | "mins" => 30,
        "limit" | "per_page" | "page_size" | "top" | "max" => 50,
        "offset" | "skip" | "cursor" => 0,
        "page" => 1,
        "rank" | "track_number" | "position" | "number" | "index" | "disc" | "disc_number" => 1,
        "line" => 12,
        "sample_rate" | "delivery_sample_rate" => 44_100,
        "bit_depth" | "delivery_bit_depth" => 16,
        "bitrate" | "delivery_bitrate" | "kbps" => 1_411,
        "channels" => 2,
        "dsd_multiplier" => 64,
        "dsd_rate" => 2_822_400,
        "width" => 1_080,
        "height" => 1_920,
        "x" => 120,
        "y" => 80,
        "bytes" | "size" | "file_size" => 1_048_576,
        "port" => 8_080,
        "code" => 404,
        "status" | "status_code" => 200,
        "version" => 1,
        "rating" | "stars" => 4,
        "score" => 87,
        "threshold" => 50,
        n if n.contains("pct") || n.contains("percent") => 42,
        "expires_in" | "ttl" => 3_600,
        "interval" => 60,
        n if n.ends_with("_days") => 30,
        "copies" | "copy" => 1,
        "guests" => 2,
        n if n.ends_with("_count")
            || n.ends_with("_plays")
            || n.ends_with("_listens")
            || n.starts_with("total") =>
        {
            128
        }
        "plays" | "listens" | "count" | "n" | "hits" | "skips" | "sessions" | "tracks"
        | "albums" | "artists" | "rows" | "pending" | "stored" | "moved" | "matched"
        | "removed" | "requested" | "resolved" | "offered" | "forwarded" | "found" | "kept"
        | "members" | "daily" | "sittings" | "imported" | "skipped" | "deleted" | "updated"
        | "inserted" | "duplicates" | "unplaced" | "candidates" | "accepted" => 128,
        // A plural is a count of something.
        n if n.ends_with('s') && !n.ends_with("ss") => 12,
        _ => 1,
    }
}

fn num_for(name: &str) -> f64 {
    match name {
        n if n.contains("hours") => 12.5,
        n if n.contains("pct") || n.contains("percent") => 42.5,
        n if ["share", "ratio", "fraction", "loyalty", "rate", "confidence", "weight"]
            .iter()
            .any(|w| n.contains(w)) =>
        {
            0.42
        }
        "lat" | "latitude" => 52.52,
        "lon" | "lng" | "longitude" => 13.405,
        n if n.contains("gain") || n.ends_with("db") || n == "volume" => -6.0,
        n if n.contains("seconds") || n.contains("duration") => 245.0,
        "bpm" | "tempo" => 120.0,
        "x" => 0.25,
        "y" => 0.75,
        "score" => 0.87,
        _ => 0.5,
    }
}

fn bool_for(name: &str) -> bool {
    !["skip", "disabled", "dry_run", "deleted", "error", "fail", "capped", "unavailable"]
        .iter()
        .any(|w| name.contains(w))
        && !matches!(
            name,
            "paused"
                | "is_transcoded"
                | "dsd_to_pcm_converted"
                | "from_env"
                | "explicit"
                | "is_admin"
                | "truncated"
                | "stale"
                | "locked"
                | "expired"
        )
}

fn bound(obj: &Map<String, Value>, key: &str) -> Option<f64> {
    obj.get(key).and_then(Value::as_f64)
}

fn clamp_int(obj: &Map<String, Value>, v: i64) -> i64 {
    let mut v = v;
    if let Some(min) = bound(obj, "minimum") {
        v = v.max(min.ceil() as i64);
    }
    if let Some(min) = bound(obj, "exclusiveMinimum") {
        v = v.max(min.floor() as i64 + 1);
    }
    if let Some(max) = bound(obj, "maximum") {
        v = v.min(max.floor() as i64);
    }
    if let Some(max) = bound(obj, "exclusiveMaximum") {
        v = v.min(max.ceil() as i64 - 1);
    }
    v
}

fn clamp_num(obj: &Map<String, Value>, v: f64) -> f64 {
    let mut v = v;
    if let Some(min) = bound(obj, "minimum") {
        v = v.max(min);
    }
    if let Some(max) = bound(obj, "maximum") {
        v = v.min(max);
    }
    let (lo, hi) = (bound(obj, "exclusiveMinimum"), bound(obj, "exclusiveMaximum"));
    match (lo, hi) {
        (Some(lo), Some(hi)) if v <= lo || v >= hi => (lo + hi) / 2.0,
        (Some(lo), _) if v <= lo => lo + 1.0,
        (_, Some(hi)) if v >= hi => hi - 1.0,
        _ => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(schema: Value, name: &str) -> Option<Value> {
        example_for(schema.as_object().unwrap(), Some(name), &Ctx::NONE)
    }

    #[test]
    fn a_schema_says_more_than_a_name() {
        assert_eq!(ex(json!({"type": "string", "enum": ["b", "a"]}), "artist"), Some(json!("b")));
        assert_eq!(
            ex(json!({"type": "string", "pattern": "^(week|month)$"}), "x"),
            Some(json!("week"))
        );
        assert_eq!(
            ex(json!({"type": "string", "format": "date-time"}), "artist"),
            Some(json!("2026-12-12T07:25:16Z"))
        );
        assert_eq!(
            ex(json!({"type": "integer", "minimum": 5, "maximum": 9}), "id"),
            Some(json!(9))
        );
        assert_eq!(ex(json!({"type": "string", "format": "binary"}), "file"), None);
        assert_eq!(ex(json!({"type": "string", "pattern": "^[0-9]{4}$"}), "x"), None);
    }

    #[test]
    fn a_name_decides_the_rest() {
        assert_eq!(ex(json!({"type": ["string", "null"]}), "artist"), Some(json!("Nina Simone")));
        assert_eq!(ex(json!({"type": "integer"}), "started_at"), Some(json!(WHEN)));
        assert_eq!(ex(json!({"type": "integer"}), "ended_at"), Some(json!(WHEN + 3_600)));
        assert_eq!(ex(json!({"type": "string"}), "mbid_release"), Some(json!(uuid_for("release"))));
        assert_eq!(ex(json!({"type": "boolean"}), "skipped"), Some(json!(false)));
        assert_eq!(ex(json!({"type": "string"}), "pressing_notes"), Some(json!("Pressing notes")));
    }

    #[test]
    #[allow(deprecated)]
    fn a_hand_written_example_is_left_alone() {
        use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
        let mut s = Schema::Object(
            ObjectBuilder::new()
                .property(
                    "artist",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .example(Some(json!("Hilary Hahn"))),
                )
                .property("title", ObjectBuilder::new().schema_type(Type::String))
                .property(
                    "plays",
                    ArrayBuilder::new()
                        .items(ObjectBuilder::new().schema_type(Type::Integer))
                        .min_items(Some(2)),
                )
                .build(),
        );
        schema_examples(&mut s, None, &Ctx::NONE);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["properties"]["artist"]["example"], json!("Hilary Hahn"));
        assert_eq!(v["properties"]["title"]["example"], json!("Feeling Good"));
        assert_eq!(v["properties"]["plays"]["example"], json!([1, 1]), "items named `play`");
        assert!(v.get("example").is_none(), "no object-level example is invented");
    }
}
