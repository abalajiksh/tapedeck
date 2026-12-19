//! The #159 bench without a server: sampled ListenBrainz histories straight
//! through the grouping, the feature vectors and the kinds of session, in
//! process. No HTTP, no SQLite, so it takes minutes rather than a night; the
//! settler's own path was checked against the spec on a real instance
//! (tools/lb-bench/run.py), and this runs the same functions it calls.
//!
//! ```text
//! LB_BENCH_WORK=~/lb-bench MB_PG_URL=postgres://… \
//!   cargo test --release --lib lb_bench -- --ignored --nocapture
//! ```
//!
//! Writes one `WORK/inproc/<shard>.json` per history, which
//! `tools/lb-bench/analyze.py` reads in place of instance databases.
//!
//! Genres: the full dump carries no MBIDs, so an artist is matched by name or
//! alias against a local MusicBrainz mirror, with production's rule (top six
//! tags with a positive count, `fetch_artist_tags`). Where a name fits several
//! artists the one with most tag votes wins, standing in for the search's
//! ranking. The mirror is read once into `WORK/artist-genres.tsv`; later runs
//! read the file and never touch Postgres. Without `MB_PG_URL` or the file,
//! genres stay empty, as on the instance bench.

use super::{clusters, feature_vec, Listen as StatListen};
use crate::sittings::{self, Listen as GroupListen};
use base64::Engine;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

type Genres = HashMap<String, Vec<String>>;

async fn load_genres(work: &Path) -> Genres {
    let tsv = work.join("artist-genres.tsv");
    if !tsv.exists() {
        let Ok(url) = std::env::var("MB_PG_URL") else {
            eprintln!("no MB_PG_URL and no {}: genres stay empty", tsv.display());
            return Genres::new();
        };
        let sep = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{sep}options=-c%20search_path%3Dmusicbrainz,public");
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&url).await.expect("MB_PG_URL");
        eprintln!("reading every artist's tags from the mirror (once)…");
        // An artist's tags, most votes first, under its name and every alias.
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "WITH g AS (
               SELECT x.artist, string_agg(lower(trim(t.name)), ';' ORDER BY x.count DESC, t.name) AS tags,
                      sum(x.count)::bigint AS votes
                 FROM artist_tag x JOIN tag t ON t.id = x.tag WHERE x.count > 0 GROUP BY x.artist)
             SELECT a.name, g.tags, g.votes FROM g JOIN artist a ON a.id = g.artist
             UNION ALL
             SELECT al.name, g.tags, g.votes FROM g JOIN artist_alias al ON al.artist = g.artist",
        )
        .fetch_all(&pool)
        .await
        .expect("artist tags");
        let mut best: HashMap<String, (i64, Vec<String>)> = HashMap::new();
        for (name, tags, votes) in rows {
            let key = crate::db::normalise_artist(&name);
            if key.is_empty() || best.get(&key).is_some_and(|b| b.0 >= votes) {
                continue;
            }
            let mut seen = HashSet::new();
            let top: Vec<String> =
                tags.split(';').filter(|t| !t.is_empty() && seen.insert(t.to_string())).take(6).map(str::to_string).collect();
            best.insert(key, (votes, top));
        }
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tsv).unwrap());
        for (k, (_, tags)) in &best {
            writeln!(f, "{k}\t{}", tags.join(";")).unwrap();
        }
        f.flush().unwrap();
        eprintln!("{} artist names with tags → {}", best.len(), tsv.display());
    }
    std::io::BufReader::new(std::fs::File::open(&tsv).unwrap())
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| {
            let (k, t) = l.split_once('\t')?;
            Some((k.to_string(), t.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect()))
        })
        .collect()
}

struct Play {
    ts: i64,
    dur: i64,
    artist: String,
    title: String,
    album: Option<String>,
}

/// A shard as Tapedeck stores it: duration as ingest derives it
/// (`duration_ms`, else `duration`), exact repeats dropped, sorted by time
/// with same-second listens in file order. Mirrors `analyze.py::shard_history`.
fn read_shard(path: &Path) -> Vec<Play> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in std::io::BufReader::new(std::fs::File::open(path).unwrap()).lines().map_while(Result::ok) {
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        let Some(ts) = d["listened_at"].as_i64() else { continue };
        let tm = &d["track_metadata"];
        let artist = tm["artist_name"].as_str().unwrap_or("").to_string();
        let title = tm["track_name"].as_str().unwrap_or("").to_string();
        if !seen.insert((ts, artist.clone(), title.clone())) {
            continue;
        }
        let ai = &tm["additional_info"];
        let num = |v: &serde_json::Value| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str()?.parse().ok());
        let dur = match num(&ai["duration_ms"]) {
            Some(ms) => ms / 1000,
            None => num(&ai["duration"]).unwrap_or(0),
        };
        out.push(Play { ts, dur, artist, title, album: tm["release_name"].as_str().map(str::to_string) });
    }
    out.sort_by_key(|p| p.ts);
    out
}

fn run_history(path: &Path, genres: &Genres) -> serde_json::Value {
    let plays = read_shard(path);
    let gl: Vec<GroupListen> = plays
        .iter()
        .enumerate()
        .map(|(i, p)| GroupListen {
            id: i as i64,
            ts: p.ts,
            duration: (p.dur > 0).then_some(p.dur),
            device_id: None,
            mark: None,
            session_id: None,
        })
        .collect();
    let groups = if gl.is_empty() {
        Vec::new()
    } else {
        let opening = sittings::opens(&gl, sittings::DEFAULT_GAP_SECS);
        sittings::group(&gl, &opening, &HashMap::new())
    };

    let mut sid = vec![-1i64; plays.len()];
    let mut members = Vec::new();
    let mut with_genre = 0usize;
    for (g, grp) in groups.iter().enumerate() {
        for &i in &grp.listens {
            sid[i] = g as i64;
        }
        if grp.listens.len() < 8 {
            continue;
        }
        let ls: Vec<StatListen> = grp
            .listens
            .iter()
            .map(|&i| {
                let p = &plays[i];
                let gs = genres.get(&crate::db::normalise_artist(&p.artist)).cloned().unwrap_or_default();
                with_genre += !gs.is_empty() as usize;
                StatListen {
                    id: i as i64,
                    ts: p.ts,
                    session_id: Some(g as i64),
                    artist: p.artist.clone(),
                    title: p.title.clone(),
                    album: p.album.clone(),
                    duration: (p.dur > 0).then_some(p.dur),
                    genres: gs,
                    ..Default::default()
                }
            })
            .collect();
        members.push(clusters::Member {
            session_id: g as i64,
            started_at: plays[grp.listens[0]].ts,
            vec: feature_vec(&ls, chrono_tz::UTC),
            mode: None,
            main_language: None,
            main_artist: None,
        });
    }
    let in_members: usize = groups.iter().filter(|g| g.listens.len() >= 8).map(|g| g.listens.len()).sum();
    let run = clusters::run(&members, &[], chrono_tz::UTC);
    let b64 = base64::engine::general_purpose::STANDARD;
    serde_json::json!({
        "rows": plays.iter().zip(&sid).map(|(p, s)| [p.ts, p.dur, *s]).collect::<Vec<_>>(),
        "vecs": members.iter().map(|m| b64.encode(m.vec.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())).collect::<Vec<_>>(),
        "run": run.as_ref().map(|r| (members.len(), r.silhouette)),
        "kinds": run.as_ref().map(|r| r.kinds.iter().map(|k| k.size).collect::<Vec<_>>()).unwrap_or_default(),
        "genre_coverage": if in_members > 0 { with_genre as f64 / in_members as f64 } else { 0.0 },
    })
}

#[tokio::test]
#[ignore = "needs WORK/shards from tools/lb-bench/sample.py"]
async fn lb_bench() {
    let work = PathBuf::from(std::env::var("LB_BENCH_WORK").unwrap_or_else(|_| format!("{}/lb-bench", std::env::var("HOME").unwrap())));
    let min: usize = std::env::var("LB_BENCH_MIN_LISTENS").ok().and_then(|s| s.parse().ok()).unwrap_or(2000);
    let genres = load_genres(&work).await;
    let out = work.join("inproc");
    std::fs::create_dir_all(&out).unwrap();

    let mut shards: Vec<PathBuf> = Vec::new();
    for d in std::fs::read_dir(work.join("shards")).unwrap().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            if f.path().extension().is_some_and(|e| e == "jsonl") {
                shards.push(f.path());
            }
        }
    }
    shards.sort();
    // Cheap pre-filter on size (a listen is well over 50 bytes), exact count after.
    shards.retain(|p| std::fs::metadata(p).map(|m| m.len() as usize >= min * 50).unwrap_or(false));
    eprintln!("{} shards to read, {} artist names with genres", shards.len(), genres.len());

    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let t0 = std::time::Instant::now();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(p) = shards.get(i) else { break };
                let dest = out.join(p.file_stem().unwrap()).with_extension("json");
                if dest.exists() {
                    continue;
                }
                let r = run_history(p, &genres);
                if r["rows"].as_array().map_or(0, |a| a.len()) < min {
                    continue;
                }
                let tmp = dest.with_extension("tmp");
                std::fs::write(&tmp, serde_json::to_vec(&r).unwrap()).unwrap();
                std::fs::rename(&tmp, &dest).unwrap();
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n % 100 == 0 {
                    eprintln!("  {n} histories · {:.0} s", t0.elapsed().as_secs_f64());
                }
            });
        }
    });
    eprintln!("{} histories written to {} in {:.0} s", done.into_inner(), out.display(), t0.elapsed().as_secs_f64());
}
