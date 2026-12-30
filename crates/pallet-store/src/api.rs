//! HTTP API.
//!
//! Native routes describe games, runtimes and sealed artifacts. The
//! `/api/v1/versions|builds|download` routes keep the shape of
//! pyrohost/warehouse (`game` + `loader`), with the Steam branch in the
//! `loader` slot, so existing warehouse clients keep working.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::builder::{Builder, GameRequest};
use crate::catalog::{Game, Source};
use crate::runtime::{RuntimeId, RUNTIMES};
use crate::store::{is_hex_id, Kind};

pub struct AppState {
    pub builder: Builder,
    pub catalog: BTreeMap<String, Game>,
    pub jobs: Mutex<HashMap<u64, Job>>,
    pub next_job: AtomicU64,
    /// One build at a time: staging dirs and SteamCMD are not shared safely.
    pub build_lock: Mutex<()>,
}

#[derive(Clone, Serialize)]
pub struct Job {
    pub id: u64,
    pub target: String,
    pub state: &'static str,
    pub artifact: Option<String>,
    pub error: Option<String>,
}

type Shared = Arc<AppState>;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/api/v1/games", get(list_games))
        .route("/api/v1/games/{key}", get(get_game))
        .route("/api/v1/games/{key}/{branch}/latest", get(latest_upstream))
        .route("/api/v1/games/{key}/{branch}/builds", get(game_builds).post(start_game_build))
        .route("/api/v1/runtimes", get(list_runtimes))
        .route("/api/v1/runtimes/{id}/builds", get(runtime_builds).post(start_runtime_build))
        .route("/api/v1/compat/{id}/builds", get(compat_builds))
        .route("/api/v1/artifacts/{id}", get(artifact))
        .route("/api/v1/artifacts/{id}/files", get(artifact_files))
        .route("/api/v1/artifacts/{id}/image", get(artifact_image))
        .route("/api/v1/metas/{sha}", get(meta_file))
        .route("/api/v1/packs/{sha}", get(pack_file))
        .route("/api/v1/jobs/{id}", get(job))
        // warehouse-compatible
        .route("/api/v1/versions", get(wh_versions))
        .route("/api/v1/builds", get(wh_builds))
        .route("/api/v1/download", get(wh_download))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(state)
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "success": false, "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

fn not_found(what: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, what.into())
}

type ApiResult<T> = Result<T, ApiError>;

fn source_kind(s: &Source) -> &'static str {
    match s {
        Source::Steamcmd { .. } => "steamcmd",
        Source::Archive { .. } => "archive",
        Source::File { .. } => "file",
    }
}

#[derive(Deserialize)]
struct GameFilter {
    runtime: Option<String>,
    source: Option<String>,
}

async fn list_games(State(s): State<Shared>, Query(f): Query<GameFilter>) -> ApiResult<Json<Value>> {
    let mut out = Vec::new();
    for g in s.catalog.values() {
        if f.runtime.as_deref().is_some_and(|r| r != g.runtime.0) || f.source.as_deref().is_some_and(|k| k != source_kind(&g.source)) {
            continue;
        }
        let latest = s.builder.store.available(&Kind::Game, &g.key, Some("public"))?.latest;
        out.push(json!({
            "key": g.key, "name": g.name, "runtime": g.runtime, "source": source_kind(&g.source),
            "branches": g.branches.iter().map(|b| &b.id).collect::<Vec<_>>(),
            "latest_artifact": latest, "status": g.status,
        }));
    }
    Ok(Json(json!({ "success": true, "count": out.len(), "data": out })))
}

async fn get_game(State(s): State<Shared>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let g = s.catalog.get(&key).ok_or_else(|| not_found(format!("game {key}")))?;
    Ok(Json(json!({ "success": true, "data": g })))
}

async fn latest_upstream(State(s): State<Shared>, Path((key, branch)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let g = s.catalog.get(&key).ok_or_else(|| not_found(format!("game {key}")))?;
    let version = s.builder.resolve(g, &branch).await?;
    let refs = s.builder.store.available(&Kind::Game, &key, Some(&branch))?;
    let sealed = refs.builds.get(&version).cloned();
    Ok(Json(json!({ "success": true, "data": { "version": version, "sealed": sealed } })))
}

async fn game_builds(State(s): State<Shared>, Path((key, branch)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let refs = s.builder.store.available(&Kind::Game, &key, Some(&branch))?;
    Ok(Json(json!({ "success": true, "data": refs })))
}

#[derive(Deserialize, Default)]
struct BuildBody {
    accept_terms: Option<String>,
    #[serde(default)]
    drop_staging: bool,
}

async fn start_game_build(
    State(s): State<Shared>,
    Path((key, branch)): Path<(String, String)>,
    body: Option<Json<BuildBody>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if !s.catalog.contains_key(&key) {
        return Err(not_found(format!("game {key}")));
    }
    let body = body.map(|b| b.0).unwrap_or_default();
    let (accept, drop_staging) = (body.accept_terms, body.drop_staging);
    let target = format!("game:{key}/{branch}");
    // Minecraft builds touch only their own staging dir, so they run side by
    // side; asking for a build that is already queued joins it.
    let parallel = key == crate::builder::MINECRAFT && crate::sources::mcjars::parse_branch(&branch).is_some();
    if parallel {
        if let Some(j) = s.jobs.lock().await.values().find(|j| j.target == target && matches!(j.state, "queued" | "running")) {
            return Ok((StatusCode::ACCEPTED, Json(json!({ "success": true, "job": j.id }))));
        }
    }
    let id = spawn_job(&s, target, !parallel, move |s| async move {
        let game = s.catalog.get(&key).expect("checked above");
        s.builder.build_game(GameRequest { game, branch: &branch, accept_terms: accept, drop_staging }).await
    })
    .await;
    Ok((StatusCode::ACCEPTED, Json(json!({ "success": true, "job": id }))))
}

async fn list_runtimes(State(s): State<Shared>) -> ApiResult<Json<Value>> {
    let mut out = Vec::new();
    for r in RUNTIMES {
        let users = s.catalog.values().filter(|g| g.runtime.0 == r.id).count();
        let latest = s.builder.store.available(&Kind::Runtime, r.id, None)?.latest;
        out.push(json!({ "id": r.id, "family": r.family, "oci": r.oci, "description": r.description, "games": users, "latest_artifact": latest }));
    }
    Ok(Json(json!({ "success": true, "data": out })))
}

async fn runtime_builds(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "success": true, "data": s.builder.store.available(&Kind::Runtime, &id, None)? })))
}

/// Prebuilt prefixes of a runtime: `builds` maps runtime artifact id
/// (`<id>:<appid>` for Proton) to the compat layer's artifact id.
async fn compat_builds(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    if RuntimeId(id.clone()).def().is_none() {
        return Err(not_found(format!("runtime {id}")));
    }
    Ok(Json(json!({ "success": true, "data": s.builder.store.available(&Kind::Compat, &id, None)? })))
}

async fn start_runtime_build(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<(StatusCode, Json<Value>)> {
    let rid = RuntimeId(id.clone());
    if rid.def().is_none() {
        return Err(not_found(format!("runtime {id}")));
    }
    let job = spawn_job(&s, format!("runtime:{id}"), true, move |s| async move { s.builder.build_runtime(&rid).await }).await;
    Ok((StatusCode::ACCEPTED, Json(json!({ "success": true, "job": job }))))
}

async fn spawn_job<F, Fut>(s: &Shared, target: String, serialize: bool, work: F) -> u64
where
    F: FnOnce(Shared) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<crate::store::Manifest>> + Send,
{
    let id = s.next_job.fetch_add(1, Ordering::Relaxed);
    s.jobs.lock().await.insert(id, Job { id, target, state: "queued", artifact: None, error: None });
    let s = s.clone();
    tokio::spawn(async move {
        let _guard = if serialize { Some(s.build_lock.lock().await) } else { None };
        if let Some(j) = s.jobs.lock().await.get_mut(&id) {
            j.state = "running";
        }
        let result = work(s.clone()).await;
        let mut jobs = s.jobs.lock().await;
        if let Some(j) = jobs.get_mut(&id) {
            match result {
                Ok(m) => {
                    j.state = "done";
                    j.artifact = Some(m.id);
                }
                Err(e) => {
                    j.state = "failed";
                    j.error = Some(format!("{e:#}"));
                }
            }
        }
    });
    id
}

async fn job(State(s): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let jobs = s.jobs.lock().await;
    let j = jobs.get(&id).ok_or_else(|| not_found(format!("job {id}")))?;
    Ok(Json(json!({ "success": true, "data": j })))
}

async fn artifact(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let m = s.builder.store.manifest(&id)?.ok_or_else(|| not_found(format!("artifact {id}")))?;
    Ok(Json(json!({ "success": true, "data": m })))
}

async fn artifact_files(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<Response> {
    if !is_hex_id(&id) {
        return Err(not_found(format!("artifact {id}")));
    }
    let bytes = tokio::fs::read(s.builder.store.files_path(&id)).await.map_err(|_| not_found(format!("artifact {id}")))?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

async fn artifact_image(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<Response> {
    let m = s.builder.store.manifest(&id)?.ok_or_else(|| not_found(format!("artifact {id}")))?;
    let file = tokio::fs::File::open(s.builder.store.image_path(&id)).await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let name = format!("{}-{}.erofs", m.key, m.version.replace(':', "-"));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, m.image.size.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::ETAG, format!("\"{id}\"")),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

/// Composefs metadata image, named by its sha256.
async fn meta_file(State(s): State<Shared>, Path(sha): Path<String>) -> ApiResult<Response> {
    if !is_hex_id(&sha) {
        return Err(not_found(format!("meta {sha}")));
    }
    stream_file(s.builder.store.meta_path(&sha), &sha).await
}

/// Object pack, named by its sha256.
async fn pack_file(State(s): State<Shared>, Path(sha): Path<String>) -> ApiResult<Response> {
    if !is_hex_id(&sha) {
        return Err(not_found(format!("pack {sha}")));
    }
    stream_file(s.builder.store.pack_path(&sha), &sha).await
}

async fn stream_file(path: std::path::PathBuf, sha: &str) -> ApiResult<Response> {
    let file = tokio::fs::File::open(&path).await.map_err(|_| not_found(sha.to_string()))?;
    let len = file.metadata().await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?.len();
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::ETAG, format!("\"{sha}\"")),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

#[derive(Deserialize)]
struct WhQuery {
    game: String,
    #[serde(default)]
    loader: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

async fn wh_versions(State(s): State<Shared>, Query(q): Query<WhQuery>) -> ApiResult<Json<Value>> {
    let branch = q.loader.unwrap_or_else(|| "public".into());
    let refs = s.builder.store.available(&Kind::Game, &q.game, Some(&branch))?;
    let data: Vec<_> = refs
        .builds
        .keys()
        .rev()
        .map(|v| json!({ "id": v, "type": if branch == "public" { "release" } else { "beta" }, "is_stable": branch == "public" }))
        .collect();
    Ok(Json(json!({ "success": true, "data": data })))
}

async fn wh_builds(State(s): State<Shared>, Query(q): Query<WhQuery>) -> ApiResult<Json<Value>> {
    let branch = q.loader.unwrap_or_else(|| "public".into());
    let refs = s.builder.store.available(&Kind::Game, &q.game, Some(&branch))?;
    let data: Vec<_> = refs
        .builds
        .iter()
        .filter(|(v, _)| q.version.as_deref().is_none_or(|want| want == v.as_str()))
        .map(|(v, id)| json!({ "id": id, "version": { "id": v }, "download_url": format!("/api/v1/artifacts/{id}/image") }))
        .collect();
    Ok(Json(json!({ "success": true, "data": data })))
}

async fn wh_download(State(s): State<Shared>, Query(q): Query<WhQuery>) -> ApiResult<Response> {
    let branch = q.loader.clone().unwrap_or_else(|| "public".into());
    let refs = s.builder.store.available(&Kind::Game, &q.game, Some(&branch))?;
    let id = match &q.version {
        Some(v) => refs.builds.get(v).cloned(),
        None => refs.latest.clone(),
    }
    .ok_or_else(|| not_found(format!("no sealed build of {}", q.game)))?;
    artifact_image(State(s), Path(id)).await
}
