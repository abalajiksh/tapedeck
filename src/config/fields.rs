//! Every instance setting, once (#142).
//!
//! Precedence, loading, `tapedeck.kdl` writes, Settings → Operations, the
//! redacted dump and the TOML/.env conversion all read this table, so a
//! setting added here appears in all of them, and one left out appears in
//! none. Per-user settings never come here: they live in the database.
//
// The line between this file and the database is design/0008 §#142: the file
// holds what's needed before the database opens and admin-only
// infrastructure, and an admin may now edit those from Settings too.

/// How a value is written, read and shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Int,
    Bool,
    /// Several values: several arguments in KDL, comma-separated in env.
    List,
    /// A file or directory.
    Path,
    /// A public address, shown as is.
    Url,
    /// Never shown, never sent to the browser; "<redacted>" in a dump.
    Secret,
    /// An address that may carry a password. Write-only in the UI like a
    /// secret; a dump keeps the rest and scrubs only the password.
    SecretUrl,
}

impl Kind {
    pub fn is_secret(self) -> bool {
        matches!(self, Kind::Secret | Kind::SecretUrl)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Int => "int",
            Kind::Bool => "bool",
            Kind::List => "list",
            Kind::Path => "path",
            Kind::Url => "url",
            Kind::Secret => "secret",
            Kind::SecretUrl => "secret_url",
        }
    }
}

/// When a change is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applies {
    /// As soon as it's saved from Settings.
    Now,
    /// At the next start. Tapedeck never restarts itself for one.
    Restart,
}

pub struct Field {
    /// The KDL path, dotted: `server.port` is `server { port 8080 }`.
    pub key: &'static str,
    /// Where `tapedeck.toml` kept it, dotted, if it did.
    pub toml: Option<&'static str>,
    /// Environment variables, the first one set winning.
    pub env: &'static [&'static str],
    pub kind: Kind,
    /// As text; empty for none.
    pub default: &'static str,
    pub applies: Applies,
    /// An admin may change it from Settings. The rest are set in the file by
    /// hand: the secret key (changing it loses every stored credential), the
    /// database locations, and the artwork switch, whose UI is the toggle in
    /// Operations.
    pub editable: bool,
    /// Read from `tapedeck.toml` and the environment only, never from or into
    /// `tapedeck.kdl`: the server-wide Plex settings, which the first start
    /// after v0.40 moved into the database.
    pub legacy: bool,
    pub group: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn f(
    key: &'static str,
    toml: Option<&'static str>,
    env: &'static [&'static str],
    kind: Kind,
    default: &'static str,
    applies: Applies,
    editable: bool,
    group: &'static str,
    label: &'static str,
    help: &'static str,
) -> Field {
    Field { key, toml, env, kind, default, applies, editable, legacy: false, group, label, help }
}

use Applies::{Now, Restart};
use Kind::*;

#[rustfmt::skip]
pub static FIELDS: &[Field] = &[
    // ── The credential key ──
    f("secret-key", None, &["TAPEDECK_SECRET_KEY"], Secret, "", Restart, false,
      "Credential key", "Credential key",
      "The key every stored service credential is encrypted with, base64. Keep a copy, and \
       never inside a database backup."),
    f("secret-key-path", Some("server.secret_key_path"), &["TAPEDECK_SECRET_KEY_PATH"], Path,
      "./tapedeck.key", Restart, false, "Credential key", "Key file",
      "Where the key is kept when it isn't in this file. Created on the first start."),
    // ── Server ──
    f("server.host", Some("server.host"), &["HOST"], Text, "0.0.0.0", Restart, true,
      "Server", "Listen address", "The address to listen on. 0.0.0.0 is every interface."),
    f("server.port", Some("server.port"), &["PORT", "ADMIN_PORT"], Int, "8080", Restart, true,
      "Server", "Port", "The port to listen on."),
    f("server.public-url", Some("server.public_url"), &["PUBLIC_URL"], Url, "", Restart, true,
      "Server", "Public address",
      "Where people reach this instance, when it isn't what the server sees, such as \
       https://tapedeck.example.com behind a reverse proxy. Published to AI connectors, so a wrong \
       one breaks them. Empty: worked out from each request."),
    f("server.trust-proxy", Some("server.trust_proxy"), &["TRUST_PROXY"], Bool, "false", Restart,
      true, "Server", "Behind a reverse proxy",
      "Believe X-Forwarded-For and X-Forwarded-Proto. Only on when a proxy you run sets them."),
    f("server.trusted-proxy-hops", Some("server.trusted_proxy_hops"),
      &["TAPEDECK_TRUSTED_PROXY_HOPS"], Int, "1", Restart, true,
      "Server", "Proxies in front", "How many reverse proxies sit in front of Tapedeck."),
    // glibc's own variable, which it reads by itself: under any other name the
    // two could disagree.
    f("server.malloc-arenas", None, &["MALLOC_ARENA_MAX"], Int, "2", Restart, true,
      "Server", "Memory pools",
      "How many separate pools (malloc arenas) memory is handed out from. Each keeps what was \
       freed in it, so fewer use less memory; more can be faster on a large machine. 0 leaves it \
       to the system. Only where the system's C library is glibc, so not in the container image."),
    // ── Storage ──
    f("database.url", Some("database.scrobble_db_url"), &["DATABASE_URL"], SecretUrl,
      "sqlite:scrobbles.db?mode=rwc", Restart, false, "Storage", "Database",
      "The listening database: a SQLite file, or a Postgres address in a Postgres build."),
    f("database.sqlite-path", Some("database.sqlite_path"), &["SQLITE_DB_PATH"], Path,
      "./tapedeck.db", Restart, false, "Storage", "Settings database", "The SQLite settings file."),
    f("database.everynoise-path", Some("database.everynoise_path"), &["EVERYNOISE_DB_PATH"], Path,
      "sqlite:everynoise.db?mode=rwc", Restart, false, "Storage", "Genre map database",
      "The Every Noise genre map, kept apart because it can be fetched again."),
    f("database.uploads-dir", Some("database.uploads_dir"), &["TAPEDECK_UPLOADS_DIR"], Path,
      "./uploads", Restart, false, "Storage", "Uploads",
      "Sleeve and booklet scans. Not in database backups: the Shelf export carries them."),
    // ── Logging ──
    f("logging.level", Some("logging.level"), &["RUST_LOG"], Text, "info", Now, true,
      "Logging", "Log level",
      "trace, debug, info, warn or error, or a filter such as tapedeck::lyrics=debug,info."),
    f("logging.file", Some("logging.file_enabled"), &["ENABLE_FILE_LOGGING"], Bool, "true",
      Restart, true, "Logging", "Write log files",
      "Needed for the log viewer in Operations."),
    f("logging.console", Some("logging.console_enabled"), &["ENABLE_CONSOLE_LOGGING"], Bool,
      "true", Restart, true, "Logging", "Log to the console", ""),
    f("logging.dir", Some("logging.dir"), &["LOG_DIR"], Path, "./logs", Restart, true,
      "Logging", "Log folder", ""),
    // ── MusicBrainz ──
    f("musicbrainz.contact", Some("musicbrainz.contact"), &["MUSICBRAINZ_CONTACT"], Text, "",
      Restart, true, "MusicBrainz", "Contact",
      "An email address or URL MetaBrainz can reach you at. Without one, MusicBrainz and Cover \
       Art Archive lookups stay off: they block clients that don't say who they are."),
    f("musicbrainz.api-url", Some("musicbrainz.api_url"), &["MUSICBRAINZ_API_URL"], Url,
      "https://musicbrainz.org/ws/2", Restart, true, "MusicBrainz", "Web service",
      "Point it at your own MusicBrainz mirror."),
    f("musicbrainz.user-agent", Some("musicbrainz.user_agent"), &["MUSICBRAINZ_USER_AGENT"], Text,
      "", Restart, true, "MusicBrainz", "User-Agent",
      "A full override. Empty builds one from the version and the contact, which is better."),
    f("musicbrainz.rate-limit", Some("musicbrainz.rate_limit_per_second"),
      &["MUSICBRAINZ_RATE_LIMIT"], Int, "1", Restart, true, "MusicBrainz", "Requests a second",
      "MusicBrainz allows one. Raise it only for your own mirror."),
    f("musicbrainz.postgres", Some("musicbrainz.postgres_enabled"),
      &["MUSICBRAINZ_POSTGRES_ENABLED"], Bool, "false", Restart, true, "MusicBrainz",
      "Use a local MusicBrainz database", "A Postgres copy of the MusicBrainz dump, read first."),
    f("musicbrainz.postgres-url", Some("musicbrainz.postgres_url"), &["MUSICBRAINZ_POSTGRES_URL"],
      SecretUrl, "", Restart, true, "MusicBrainz", "Local MusicBrainz database",
      "postgres://user:password@host/musicbrainz"),
    // ── Forwarding ──
    f("listenbrainz.url", Some("listenbrainz.url"), &["LISTENBRAINZ_URL"], Url,
      "https://api.listenbrainz.org", Restart, true, "Forwarding", "ListenBrainz server",
      "Change it to forward to a self-hosted ListenBrainz."),
    f("lastfm.api-key", Some("lastfm.api_key"), &["LASTFM_API_KEY"], Secret, "", Now, true,
      "Forwarding", "Last.fm API key",
      "This instance's own Last.fm application, from last.fm/api/account/create. Set the key and \
       the secret together; with neither, the built-in application is used, and reading from \
       Last.fm with it needs Last.fm Pro."),
    f("lastfm.api-secret", Some("lastfm.api_secret"), &["LASTFM_API_SECRET"], Secret, "", Now,
      true, "Forwarding", "Last.fm shared secret", ""),
    // ── Sources ──
    f("sources.networks", Some("sources.networks"), &["TAPEDECK_SOURCE_NETWORKS"], List, "",
      Restart, true, "Sources", "Networks members' sources may reach",
      "Private networks, such as 192.168.178.0/24, a member's media server may be on. Admins' \
       sources reach anywhere; members' reach only the internet and these."),
    f("upnp.discovery", None, &["TAPEDECK_UPNP_DISCOVERY"], Bool, "true", Restart, true,
      "Sources", "Look for UPnP renderers",
      "Lets people search the network for UPnP/DLNA players, and finds a player again after its \
       address changed. In a container this needs host networking; without it, add a player by \
       the address of its description."),
    f("upnp.callback-url", None, &["TAPEDECK_UPNP_CALLBACK_URL"], Url, "", Restart, true,
      "Sources", "Address UPnP renderers can reach",
      "This server as seen from the players' network, such as http://192.168.1.20:8080. With it, \
       players report changes at once; without it, they are asked every few seconds."),
    f("radio.directory", None, &["TAPEDECK_RADIO_DIRECTORY"], Bool, "true", Restart, true,
      "Sources", "Search the world's radio stations",
      "Lets people look for stations in the Radio Browser directory. Only what they type is \
       sent, and only when they search."),
    f("radio.directory-url", None, &["TAPEDECK_RADIO_DIRECTORY_URL"], Url, "", Restart, true,
      "Sources", "Station directory address",
      "Empty for the public Radio Browser. A mirror you run yourself goes here."),
    f("radio.packs-dir", None, &["TAPEDECK_RADIO_PACKS_DIR"], Path, "", Restart, false,
      "Sources", "Your own station packs",
      "A folder of .kdl files describing stations and where each says what is on. A pack with a \
       bundled one's id replaces it. The format is in integrations/radio/README.md."),
    // ── Services outside this network (#183) ──
    f("network.proxy", None, &["TAPEDECK_PROXY"], SecretUrl, "", Now, true,
      "Network", "Proxy for outside services",
      "Sends requests to MusicBrainz, Cover Art Archive, Deezer, Discogs, Last.fm, ListenBrainz \
       and the other services through this address, such as socks5h://127.0.0.1:1080 or \
       http://user:password@proxy.example.com:3128. socks5h also looks names up at the proxy. \
       Media servers, players, radio stations and other Tapedeck instances are always reached \
       directly. While the proxy is down, those services are not asked."),
    f("network.proxy-bypass", None, &["TAPEDECK_PROXY_BYPASS"], List, "", Now, true,
      "Network", "Reach without the proxy",
      "Names or networks to reach directly, such as example.org or 203.0.113.0/24. A name covers \
       everything under it. Addresses on your own network never use the proxy."),
    // ── Custom scoring (#181) ──
    f("scoring.scripts", None, &["TAPEDECK_SCORING_SCRIPTS"], Text, "chosen", Restart, true,
      "Custom scoring", "Who may use a scoring script",
      "off, chosen or everyone. A script is a member's own Luau program that scores their own \
       listens. It runs sandboxed, one at a time, with up to an eighth of this machine's memory. \
       chosen leaves it to an admin, member by member, on the Users page."),
    // ── Lyrics ──
    f("lyrics.lrclib-url", None, &["TAPEDECK_LRCLIB_URL"], Url, "https://lrclib.net", Restart,
      true, "Lyrics", "LRCLIB address", "Where lyrics are looked up. Change it for a mirror."),
    f("lyrics.backfill-disabled", None, &["TAPEDECK_DISABLE_LYRICS_BACKFILL"], Bool, "false", Now,
      true, "Lyrics", "Stop fetching lyrics in the background",
      "Lyrics already here stay readable, and one can still be looked up by hand."),
    // ── Artwork and descriptions ──
    f("artwork.lookups", None, &["TAPEDECK_ARTWORK_LOOKUPS"], Bool, "true", Restart, false,
      "Artwork", "Artwork lookups allowed",
      "Off keeps every picture lookup off, whatever the Artwork lookups switch in Settings → \
       Operations says. That switch is the everyday one; this is for an instance that must \
       never ask."),
    f("bio.audiodb-key", None, &["TAPEDECK_AUDIODB_KEY"], Secret, "", Restart, true,
      "Artwork", "TheAudioDB key", "For artist descriptions from TheAudioDB."),
    f("bio.apple-music-token", None, &["TAPEDECK_APPLE_MUSIC_TOKEN"], Secret, "", Restart, true,
      "Artwork", "Apple Music developer token", "For artist descriptions from Apple Music."),
    f("bio.apple-music-storefront", None, &["TAPEDECK_APPLE_MUSIC_STOREFRONT"], Text, "", Restart,
      true, "Artwork", "Apple Music storefront", "A country code, such as de or us."),
    // ── Metadata services: this instance's own applications (#194) ──
    // `app_settings` rows until v0.141.0, still read last: see
    // `instance_credentials`. A person's own account link is not one of these.
    f("discogs.token", None, &["TAPEDECK_DISCOGS_TOKEN"], Secret, "", Now, true,
      "Metadata services", "Discogs personal token",
      "For barcode lookups. Either this or the key and secret; this wins when both are set."),
    f("discogs.key", None, &["TAPEDECK_DISCOGS_KEY", "Consumer_Key"], Secret, "", Now, true,
      "Metadata services", "Discogs consumer key",
      "An application's key and secret, from discogs.com/settings/developers."),
    f("discogs.secret", None, &["TAPEDECK_DISCOGS_SECRET", "Consumer_Secret"], Secret, "", Now,
      true, "Metadata services", "Discogs consumer secret", ""),
    f("tidal.client-id", None,
      &["TAPEDECK_TIDAL_CLIENT_ID", "TIDAL_CLIENTID", "TIDAL_CLIENT_ID"], Secret, "", Now, true,
      "Metadata services", "TIDAL client ID",
      "This instance's own application, from developer.tidal.com. Changing it disconnects every \
       TIDAL account here."),
    f("tidal.client-secret", None,
      &["TAPEDECK_TIDAL_CLIENT_SECRET", "TIDAL_CLIENTSECRET", "TIDAL_CLIENT_SECRET"], Secret, "",
      Now, true, "Metadata services", "TIDAL client secret", ""),
    f("setlistfm.api-key", None, &["TAPEDECK_SETLISTFM_API_KEY", "SETLISTFM_API_KEY"], Secret, "",
      Restart, true, "Metadata services", "setlist.fm API key",
      "Lets anyone here fill in a concert from its setlist.fm page. Free, from \
       setlist.fm/settings/api."),
    f("setlistfm.api-url", None, &["TAPEDECK_SETLISTFM_API_URL"], Url, "", Restart, true,
      "Metadata services", "setlist.fm API address",
      "Empty for setlist.fm's own. The key is sent here."),
    f("everynoise.contact", None, &["TAPEDECK_EVERYNOISE_CONTACT"], Text, "", Now, true,
      "Metadata services", "Genre map contact",
      "An email address sent with the genre-map scrape, so the site's owner can reach you. The \
       scrape doesn't start without one."),
    // ── Audio analysis beside this instance ──
    // `app_settings` rows until v0.143.0, as the metadata services were.
    f("amai.url", None, &["TAPEDECK_AMAI_URL"], Url, "", Now, true,
      "Audio analysis", "AudioMuse-AI address", "Such as http://192.168.1.20:8000."),
    f("amai.token", None, &["TAPEDECK_AMAI_TOKEN"], Secret, "", Now, true,
      "Audio analysis", "AudioMuse-AI API token", ""),
    f("amai.server", None, &["TAPEDECK_AMAI_SERVER"], Text, "", Now, true,
      "Audio analysis", "AudioMuse-AI media server",
      "Which of AudioMuse-AI's media servers your listens come from, by name. Empty is its \
       default one."),
    f("vafthrudnir.url", None, &["TAPEDECK_VAFTHRUDNIR_URL"], Url, "", Now, true,
      "Audio analysis", "Vafthrudnir address", "Such as http://192.168.1.20:8780."),
    f("vafthrudnir.token", None, &["TAPEDECK_VAFTHRUDNIR_TOKEN"], Secret, "", Now, true,
      "Audio analysis", "Vafthrudnir token", "Made in Vafthrudnir's Settings → Tapedeck."),
    // ── Metrics ──
    f("metrics.token", None, &["TAPEDECK_METRICS_TOKEN"], Secret, "", Now, true,
      "Metrics", "Metrics token",
      "Lets Prometheus read /metrics with this as its bearer token. Without one, only an admin's \
       session can."),
    // ── Signing in (#96) ──
    // Read at every sign-in (`auth::Settings`), so all of it applies at once.
    f("auth.disable-password-login", None, &["TAPEDECK_DISABLE_PASSWORD_LOGIN"], Bool, "false",
      Now, true, "Signing in", "No passwords for members",
      "Members sign in through the provider or directory below, not with a Tapedeck password. \
       Admins who have a password can always use it, so a provider that is down locks nobody out. \
       Ignored while no provider or directory is set."),
    f("auth.allow-signup", None, &["TAPEDECK_AUTH_ALLOW_SIGNUP"], Bool, "false", Now, true,
      "Signing in", "Make accounts for new people",
      "Somebody the provider or directory knows and Tapedeck doesn't gets an account on their \
       first sign-in. With a provider open to the public, set its allowed groups too."),
    f("auth.auto-link-by-verified-email", None, &["TAPEDECK_AUTH_AUTO_LINK_BY_VERIFIED_EMAIL"],
      Bool, "false", Now, true, "Signing in", "Match people by email",
      "Connects a first sign-in to the account that already has the same address at another \
       provider, or is named after it, when the provider says the address is verified. Whoever \
       controls addresses at the provider then controls those accounts. Off, people connect their \
       own from Settings."),
    f("oidc.issuer", None, &["TAPEDECK_OIDC_ISSUER"], Url, "", Now, true,
      "OpenID Connect", "Issuer",
      "The provider's address exactly as it gives it, such as https://auth.example.com. http is \
       taken only for an address on your own network."),
    f("oidc.client-id", None, &["TAPEDECK_OIDC_CLIENT_ID"], Text, "", Now, true,
      "OpenID Connect", "Client id",
      "Register Tapedeck at the provider with the redirect address \
       <public address>/api/auth/oidc/<id>/callback."),
    f("oidc.client-secret", None, &["TAPEDECK_OIDC_CLIENT_SECRET"], Secret, "", Now, true,
      "OpenID Connect", "Client secret", "Empty for a public client."),
    f("oidc.id", None, &["TAPEDECK_OIDC_ID"], Text, "sso", Now, true,
      "OpenID Connect", "Id in addresses",
      "Lowercase letters, digits and hyphens. Part of the redirect address."),
    f("oidc.name", None, &["TAPEDECK_OIDC_NAME"], Text, "single sign-on", Now, true,
      "OpenID Connect", "Name on the button", "Shown as \"Sign in with …\"."),
    f("oidc.scopes", None, &["TAPEDECK_OIDC_SCOPES"], List, "openid,profile,email", Now, true,
      "OpenID Connect", "Scopes",
      "What to ask the provider for. Many need groups added before they send any."),
    f("oidc.username-claim", None, &["TAPEDECK_OIDC_USERNAME_CLAIM"], Text, "preferred_username",
      Now, true, "OpenID Connect", "Username claim", ""),
    f("oidc.display-name-claim", None, &["TAPEDECK_OIDC_DISPLAY_NAME_CLAIM"], Text, "name", Now,
      true, "OpenID Connect", "Display name claim", ""),
    f("oidc.email-claim", None, &["TAPEDECK_OIDC_EMAIL_CLAIM"], Text, "email", Now, true,
      "OpenID Connect", "Email claim", ""),
    f("oidc.groups-claim", None, &["TAPEDECK_OIDC_GROUPS_CLAIM"], Text, "groups", Now, true,
      "OpenID Connect", "Groups claim", ""),
    f("oidc.allowed-groups", None, &["TAPEDECK_OIDC_ALLOWED_GROUPS"], List, "", Now, true,
      "OpenID Connect", "Allowed groups",
      "Only members of one of these get in. Empty lets everybody the provider knows try."),
    f("oidc.admin-groups", None, &["TAPEDECK_OIDC_ADMIN_GROUPS"], List, "", Now, true,
      "OpenID Connect", "Admin groups",
      "Members of one of these are admins and nobody else signing in this way is, checked at each \
       sign-in. The last admin stays one. Empty leaves roles to Settings."),
    f("oidc.ca-file", None, &["TAPEDECK_OIDC_CA_FILE"], Path, "", Now, true,
      "OpenID Connect", "Certificate authority",
      "A PEM file with your own authority's certificate, when the provider's isn't publicly \
       trusted."),
    f("oidc.logout", None, &["TAPEDECK_OIDC_LOGOUT"], Bool, "false", Now, true,
      "OpenID Connect", "Sign out there too",
      "Signing out of Tapedeck also ends the session at the provider, where it supports that."),
    f("ldap.url", None, &["TAPEDECK_LDAP_URL"], Url, "", Now, true,
      "LDAP", "Directory address",
      "ldaps://directory.example.com, or ldap:// which switches to TLS (StartTLS) before anything \
       is sent."),
    f("ldap.allow-insecure-plaintext", None, &["TAPEDECK_LDAP_ALLOW_INSECURE_PLAINTEXT"], Bool,
      "false", Now, true, "LDAP", "Allow ldap:// without TLS",
      "Sends everyone's passwords over the network readable. Only for a directory on this machine."),
    f("ldap.ca-file", None, &["TAPEDECK_LDAP_CA_FILE"], Path, "", Now, true,
      "LDAP", "Certificate authority",
      "A PEM file with your own authority's certificate, when the directory's isn't publicly \
       trusted."),
    f("ldap.bind-dn", None, &["TAPEDECK_LDAP_BIND_DN"], Text, "", Now, true,
      "LDAP", "Search account",
      "The read-only account that looks people up, such as \
       uid=tapedeck,ou=people,dc=example,dc=com. Empty looks them up anonymously."),
    f("ldap.bind-password", None, &["TAPEDECK_LDAP_BIND_PASSWORD"], Secret, "", Now, true,
      "LDAP", "Search account's password", ""),
    f("ldap.base-dn", None, &["TAPEDECK_LDAP_BASE_DN"], Text, "", Now, true,
      "LDAP", "Where people are", "Such as ou=people,dc=example,dc=com."),
    f("ldap.user-filter", None, &["TAPEDECK_LDAP_USER_FILTER"], Text,
      "(&(objectClass=person)(|(uid={username})(mail={username})))", Now, true,
      "LDAP", "Filter for a person",
      "{username} is what was typed. It has to find exactly one entry. Active Directory: \
       (&(objectClass=user)(sAMAccountName={username}))"),
    f("ldap.uuid-attribute", None, &["TAPEDECK_LDAP_UUID_ATTRIBUTE"], Text, "entryUUID", Now, true,
      "LDAP", "Attribute that never changes",
      "What an account is known by when its name or place in the directory changes: entryUUID, \
       objectGUID (Active Directory) or ipaUniqueID (FreeIPA). dn uses the entry's full name, \
       and a move then loses the account."),
    f("ldap.username-attribute", None, &["TAPEDECK_LDAP_USERNAME_ATTRIBUTE"], Text, "uid", Now,
      true, "LDAP", "Username attribute", ""),
    f("ldap.display-name-attribute", None, &["TAPEDECK_LDAP_DISPLAY_NAME_ATTRIBUTE"], Text, "cn",
      Now, true, "LDAP", "Display name attribute", ""),
    f("ldap.email-attribute", None, &["TAPEDECK_LDAP_EMAIL_ATTRIBUTE"], Text, "mail", Now, true,
      "LDAP", "Email attribute", ""),
    f("ldap.group-filter", None, &["TAPEDECK_LDAP_GROUP_FILTER"], Text, "", Now, true,
      "LDAP", "Filter for groups",
      "Such as (&(objectClass=groupOfNames)(member={dn})), where {dn} is the person's entry \
       and {username} their username. Empty reads their memberOf attribute."),
    f("ldap.group-base-dn", None, &["TAPEDECK_LDAP_GROUP_BASE_DN"], Text, "", Now, true,
      "LDAP", "Where groups are", "Empty looks where people are."),
    f("ldap.allowed-groups", None, &["TAPEDECK_LDAP_ALLOWED_GROUPS"], List, "", Now, true,
      "LDAP", "Allowed groups",
      "Only members of one of these get in. A group's short name; its full DN works too, written \
       in the file. Empty lets everybody the filter finds try."),
    f("ldap.admin-groups", None, &["TAPEDECK_LDAP_ADMIN_GROUPS"], List, "", Now, true,
      "LDAP", "Admin groups",
      "Members of one of these are admins and nobody else signing in this way is, checked at each \
       sign-in. The last admin stays one. Empty leaves roles to Settings."),
    // ── Legacy: server-wide Plex, long since moved into the database ──
    legacy_plex("plex.enabled", "sources.plex.enabled", &["PLEX_ENABLED"], Bool),
    legacy_plex("plex.url", "sources.plex.url", &["PLEX_URL"], Url),
    legacy_plex("plex.token", "sources.plex.token", &["PLEX_TOKEN"], Secret),
    legacy_plex("plex.users-allow", "sources.plex.users_allow", &["PLEX_USERS_ALLOW"], List),
    legacy_plex("plex.users-block", "sources.plex.users_block", &["PLEX_USERS_BLOCK"], List),
    legacy_plex("plex.devices-allow", "sources.plex.devices_allow", &["PLEX_DEVICES_ALLOW"], List),
    legacy_plex("plex.devices-block", "sources.plex.devices_block", &["PLEX_DEVICES_BLOCK"], List),
    legacy_plex("plex.libraries-allow", "sources.plex.libraries_allow", &["PLEX_LIBRARIES_ALLOW"],
      List),
    legacy_plex("plex.libraries-block", "sources.plex.libraries_block", &["PLEX_LIBRARIES_BLOCK"],
      List),
];

const fn legacy_plex(
    key: &'static str,
    toml: &'static str,
    env: &'static [&'static str],
    kind: Kind,
) -> Field {
    Field {
        key,
        toml: Some(toml),
        env,
        kind,
        default: "",
        applies: Applies::Restart,
        editable: false,
        legacy: true,
        group: "legacy",
        label: key,
        help: "",
    }
}

pub fn field(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.key == key)
}

/// Read from the environment, never from a file, and never written by
/// Tapedeck: a production `tapedeck.kdl` copied onto a replica must not be
/// able to make it forward listens.
pub const ENV_ONLY: &[&str] =
    &["TAPEDECK_REPLICA", "TAPEDECK_CARD_DIR", "TAPEDECK_MIXDOWN_STYLE", "TAPEDECK_CONFIG"];
