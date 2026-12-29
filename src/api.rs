//! The HTTP API:
//!
//! - `PUT /v1/account` creates the account of the token, if it does not exist.
//! - `DELETE /v1/account` deletes the account and all its records.
//! - `GET /v1/changes?since=N` gives the records that changed after the cursor `N`.
//! - `POST /v1/changes` writes records, or answers 409 if the client did not pull every change.
//!
//! Each request has the header `Authorization: Bearer <token>`. The token is a random secret that Lazybird derives from
//! the sync key, so one fast hash is enough to store it safely.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Query, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::store::{Changes, Push, Record, Store};

const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECORDS: usize = 1000;
const MAX_ID_LENGTH: usize = 64;
/// Shorter tokens could be guessed.
const MIN_TOKEN_LENGTH: usize = 40;

#[derive(Clone)]
pub struct Server {
    store: Arc<Mutex<Store>>,
    signups: bool,
    history_retention_days: u32,
}

impl Server {
    /// 0 `history_retention_days` keep the history forever.
    pub fn new(store: Store, signups: bool, history_retention_days: u32) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            signups,
            history_retention_days,
        }
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        // A transaction that panics rolls back, so the store is still good.
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn expire_history(&self) {
        if self.history_retention_days == 0 {
            return;
        }
        let written_before = now() - i64::from(self.history_retention_days) * 24 * 60 * 60;
        match self.store().expire_history(written_before) {
            Ok(0) => {}
            Ok(count) => println!("Deleted {count} old history records"),
            Err(error) => eprintln!("Unable to delete old history: {error:#}"),
        }
    }
}

/// In seconds since 1970.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

pub fn router(server: Server) -> Router {
    Router::new()
        .route("/", get(|| async { "Lazybird Sync is running.\n" }))
        .route("/v1/account", put(create_account).delete(delete_account))
        .route("/v1/changes", get(pull).post(push))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(server)
}

enum Error {
    Status(StatusCode, &'static str),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Status(status, message) => (status, message).into_response(),
            Self::Internal(error) => {
                eprintln!("Unable to answer a request: {error:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "The server failed").into_response()
            }
        }
    }
}

fn hash_of(token: &str) -> Option<[u8; 32]> {
    (token.len() >= MIN_TOKEN_LENGTH).then(|| Sha256::digest(token).into())
}

fn token_hash(headers: &HeaderMap) -> Result<[u8; 32], Error> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(hash_of)
        .ok_or(Error::Status(StatusCode::UNAUTHORIZED, "No valid token"))
}

/// The account of the request. Axum gets it before it reads the body, so a stranger cannot make the server hold one.
struct Account(i64);

impl FromRequestParts<Server> for Account {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, server: &Server) -> Result<Self, Error> {
        let hash = token_hash(&parts.headers)?;
        let account = server.store().account(&hash)?;
        account
            .map(Self)
            .ok_or(Error::Status(StatusCode::UNAUTHORIZED, "No such account"))
    }
}

async fn create_account(
    State(server): State<Server>,
    headers: HeaderMap,
) -> Result<StatusCode, Error> {
    let hash = token_hash(&headers)?;
    let store = server.store();
    if store.account(&hash)?.is_none() {
        if !server.signups {
            return Err(Error::Status(
                StatusCode::FORBIDDEN,
                "This server accepts no new accounts",
            ));
        }
        store.create_account(&hash)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_account(
    State(server): State<Server>,
    Account(account): Account,
) -> Result<StatusCode, Error> {
    server.store().delete_account(account)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Since {
    since: i64,
}

#[derive(Serialize)]
struct Pulled {
    #[serde(flatten)]
    changes: Changes,
    history_retention_days: u32,
}

async fn pull(
    State(server): State<Server>,
    Account(account): Account,
    Query(Since { since }): Query<Since>,
) -> Result<Json<Pulled>, Error> {
    let changes = server.store().changes(account, since, MAX_RECORDS)?;
    Ok(Json(Pulled {
        changes,
        history_retention_days: server.history_retention_days,
    }))
}

#[derive(Deserialize)]
struct PushRequest {
    cursor: i64,
    records: Vec<Record>,
}

#[derive(Serialize)]
struct Pushed {
    cursor: i64,
}

async fn push(
    State(server): State<Server>,
    Account(account): Account,
    Json(request): Json<PushRequest>,
) -> Result<Json<Pushed>, Error> {
    if request.records.len() > MAX_RECORDS
        || request
            .records
            .iter()
            .any(|record| record.id.is_empty() || record.id.len() > MAX_ID_LENGTH)
    {
        return Err(Error::Status(StatusCode::BAD_REQUEST, "Invalid records"));
    }
    let pushed = server
        .store()
        .push(account, request.cursor, &request.records, now())?;
    match pushed {
        Push::Accepted { cursor } => Ok(Json(Pushed { cursor })),
        Push::Conflict => Err(Error::Status(
            StatusCode::CONFLICT,
            "There are newer changes to pull",
        )),
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt as _;
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    use super::*;

    const ALICE: &str = "alice-alice-alice-alice-alice-alice-alice-";
    const BOB: &str = "bob-bob-bob-bob-bob-bob-bob-bob-bob-bob-bob";

    struct TestServer {
        server: Server,
        directory: tempfile::TempDir,
    }

    impl TestServer {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open(&directory.path().join("sync.db")).unwrap();
            let server = Server::new(store, true, 1825);
            Self { server, directory }
        }

        async fn send(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = router(self.server.clone()).oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice(&body).unwrap_or_default())
        }

        async fn sign_up(&self, token: &str) -> u16 {
            self.send("PUT", "/v1/account", token, Value::Null).await.0
        }

        async fn push(&self, token: &str, cursor: i64, records: Value) -> (u16, Value) {
            let body = json!({ "cursor": cursor, "records": records });
            self.send("POST", "/v1/changes", token, body).await
        }

        async fn pull(&self, token: &str, since: i64) -> Value {
            let path = format!("/v1/changes?since={since}");
            let (status, body) = self.send("GET", &path, token, Value::Null).await;
            assert_eq!(status, 200);
            body
        }
    }

    fn page(id: &str, data: impl Into<Value>) -> Value {
        json!({ "collection": "history", "id": id, "data": data.into() })
    }

    #[tokio::test]
    async fn a_second_machine_gets_only_what_changed_since_its_last_pull() {
        let test = TestServer::new();
        assert_eq!(test.sign_up(ALICE).await, 204);
        let first = test
            .push(ALICE, 0, json!([page("a", "1"), page("b", "1")]))
            .await;
        assert_eq!(first, (200, json!({ "cursor": 2 })));
        assert_eq!(
            test.pull(ALICE, 0).await,
            json!({ "records": [page("a", "1"), page("b", "1")], "cursor": 2, "latest": 2, "history_retention_days": 1825 })
        );

        test.push(ALICE, 2, json!([page("a", "2")])).await;
        let changed = test.pull(ALICE, 2).await;
        assert_eq!(changed["records"], json!([page("a", "2")]));
        assert_eq!(changed["cursor"], 3);
        assert_eq!(test.pull(ALICE, 3).await["records"], json!([]));
    }

    #[tokio::test]
    async fn a_push_that_missed_a_change_writes_nothing() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        test.push(ALICE, 0, json!([page("a", "first")])).await;
        let (status, _) = test
            .push(ALICE, 0, json!([page("a", "late"), page("b", "late")]))
            .await;
        assert_eq!(status, 409);
        assert_eq!(
            test.pull(ALICE, 0).await["records"],
            json!([page("a", "first")])
        );
    }

    #[tokio::test]
    async fn null_data_deletes_the_record() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        test.push(ALICE, 0, json!([page("a", "1")])).await;
        let (_, pushed) = test.push(ALICE, 1, json!([page("a", Value::Null)])).await;
        assert_eq!(pushed["cursor"], 2);
        let changes = test.pull(ALICE, 0).await;
        assert_eq!(
            (&changes["records"], &changes["cursor"]),
            (&json!([]), &json!(2))
        );
    }

    #[tokio::test]
    async fn accounts_do_not_see_each_other() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        test.sign_up(BOB).await;
        test.push(ALICE, 0, json!([page("a", "alice")])).await;
        assert_eq!(test.pull(BOB, 0).await["records"], json!([]));
        assert_eq!(test.push(BOB, 0, json!([page("a", "bob")])).await.0, 200);

        assert_eq!(
            test.send("DELETE", "/v1/account", ALICE, Value::Null)
                .await
                .0,
            204
        );
        assert_eq!(
            test.send("GET", "/v1/changes?since=0", ALICE, Value::Null)
                .await
                .0,
            401
        );
        assert_eq!(
            test.pull(BOB, 0).await["records"],
            json!([page("a", "bob")])
        );
    }

    #[tokio::test]
    async fn unknown_and_short_tokens_are_refused() {
        let test = TestServer::new();
        assert_eq!(test.push(ALICE, 0, json!([])).await.0, 401);
        assert_eq!(test.sign_up("short").await, 401);
    }

    #[tokio::test]
    async fn closed_signups_refuse_only_new_accounts() {
        let mut test = TestServer::new();
        test.sign_up(ALICE).await;
        test.server.signups = false;
        assert_eq!(test.sign_up(ALICE).await, 204);
        assert_eq!(test.sign_up(BOB).await, 403);
    }

    #[tokio::test]
    async fn a_deleted_account_leaves_no_records() {
        let test = TestServer::new();
        for user in [ALICE, BOB] {
            test.sign_up(user).await;
            assert_eq!(
                test.push(user, 0, json!([page("a page", "x")])).await.0,
                200
            );
        }
        let delete = async |token: &str| {
            let request = Request::delete("/v1/account")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let response = router(test.server.clone()).oneshot(request).await.unwrap();
            response.status().as_u16()
        };
        assert_eq!(delete(ALICE).await, 204);
        assert_eq!(delete(ALICE).await, 401);

        // The same token gets an empty account, and the other account keeps its data.
        test.sign_up(ALICE).await;
        assert_eq!(test.pull(ALICE, 0).await["records"], json!([]));
        assert_eq!(
            test.pull(BOB, 0).await["records"].as_array().unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn long_changes_come_in_parts() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        for part in 0..2 {
            let records: Vec<_> = (0..800)
                .map(|n| page(&format!("{part}-{n}"), "x"))
                .collect();
            assert_eq!(test.push(ALICE, part * 800, json!(records)).await.0, 200);
        }
        let first = test.pull(ALICE, 0).await;
        assert_eq!(first["records"].as_array().unwrap().len(), 1000);
        assert_eq!(
            (&first["cursor"], &first["latest"]),
            (&json!(1000), &json!(1600))
        );
        let second = test.pull(ALICE, 1000).await;
        assert_eq!(second["records"].as_array().unwrap().len(), 600);
        assert_eq!(second["cursor"], 1600);
    }

    #[tokio::test]
    async fn only_old_history_expires() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        let account = test
            .server
            .store()
            .account(&Sha256::digest(ALICE))
            .unwrap()
            .unwrap();
        let write = |cursor, collection, id: &str, at| {
            let records = [Record {
                collection,
                id: id.into(),
                data: Some("x".into()),
            }];
            test.server
                .store()
                .push(account, cursor, &records, at)
                .unwrap();
        };
        use crate::store::Collection::{Bookmarks, History};
        write(0, History, "old", 0);
        write(1, Bookmarks, "tree", 0);
        write(2, History, "new", now());
        test.server.expire_history();
        let ids: Vec<_> = test.pull(ALICE, 0).await["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, ["tree", "new"]);
    }

    #[tokio::test]
    async fn a_backup_is_a_complete_database() {
        let test = TestServer::new();
        test.sign_up(ALICE).await;
        test.push(ALICE, 0, json!([page("a", "1")])).await;
        let copy = test.directory.path().join("backup.db");
        test.server.store().backup(&copy).unwrap();
        assert!(test.server.store().backup(&copy).is_err());

        let store = Store::open(&copy).unwrap();
        let account = store.account(&Sha256::digest(ALICE)).unwrap().unwrap();
        assert_eq!(store.changes(account, 0, 10).unwrap().records.len(), 1);
    }
}
