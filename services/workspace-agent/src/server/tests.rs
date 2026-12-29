use super::*;
use crate::Settings;
use reqwest::Client;

async fn fixture() -> (tempfile::TempDir, Node, String, Client) {
    let tmp = tempfile::tempdir().unwrap();
    let node = Node::open(Settings::testing(tmp.path().join("node"), "worktree")).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let router = routes(node.clone());
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    (
        tmp,
        node,
        base,
        Client::builder().no_proxy().build().unwrap(),
    )
}

#[tokio::test]
async fn management_token_is_the_only_node_credential() {
    let (_dir, n, base, http) = fixture().await;
    for key in ["", "invalid"] {
        assert_eq!(
            http.get(format!("{base}/health"))
                .bearer_auth(key)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    for path in ["joint/exec", "tools/0fad028c-4d79-45f9-aea4-fd6eff21f384"] {
        assert_eq!(
            http.post(format!("{base}/{path}"))
                .json(&json!({}))
                .bearer_auth("invalid")
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert_eq!(
        http.post(format!("{base}/joint/exec"))
            .json(&json!({}))
            .bearer_auth(&n.cfg.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let raw = "https://secret:password@example.test";
    let bad=http.post(format!("{base}/operations")).bearer_auth(&n.cfg.token).json(&json!({"id":Uuid::new_v4(),"node":n.id,"command":{"op":"workspace.create","params":{"bogus":raw}}})).send().await.unwrap();
    assert_eq!(bad.status(), 422);
    assert!(!bad.text().await.unwrap().contains("secret"));
}

#[tokio::test]
async fn disconnect_subscribe_cancel_and_replay_share_the_same_job() {
    let (_dir, n, base, http) = fixture().await;
    let slots = n
        .workers
        .clone()
        .acquire_many_owned(n.cfg.workers as u32)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let url = format!("{base}/operations");
    let state = format!("{url}/{id}");
    let payload = json!({"id":id,"node":n.id,"command":{"op":"workspace.create","params":{"workspace_path":n.root.join("workspaces/queued")}}});
    for _ in 0..2 {
        let response = http
            .post(&url)
            .bearer_auth(&n.cfg.token)
            .header("Prefer", "respond-async")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.json::<Value>().await.unwrap()["status"], "ACTIVE");
    }
    assert_eq!(n.jobs.lock().len(), 1);
    let mut stream = http
        .get(format!("{state}/events"))
        .bearer_auth(&n.cfg.token)
        .send()
        .await
        .unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    drop(stream);
    assert!(http
        .delete(&state)
        .bearer_auth(&n.cfg.token)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    // Cancelling a queued operation cannot depend on another job releasing a slot.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !n.jobs.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(15)).await
        }
    })
    .await
    .unwrap();
    drop(slots);
    let reply = http
        .post(&url)
        .bearer_auth(&n.cfg.token)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.json::<Value>().await.unwrap()["status"], "CANCELLED");
    assert!(!n.root.join("workspaces/queued").exists());
    assert_eq!(
        existing(&n, &id.to_string()).unwrap()["status"],
        "CANCELLED"
    );
}

#[test]
fn exclusive_store_restarts_fence_orphans_and_preserve_completed_results() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Node::open(Settings::testing(dir.path().to_owned(), "worktree"));
    let n = open().unwrap();
    assert!(open().is_err());
    for status in ["COMPLETED", "ACTIVE"] {
        n.db.lock()
            .execute(
                "INSERT INTO operations(id,digest,body) VALUES(?1,'hash',?2)",
                params![status, json!({"status":status}).to_string()],
            )
            .unwrap();
    }
    drop(n);
    let n = open().unwrap();
    assert_eq!(
        existing(&n, "ACTIVE").unwrap()["failure"]["code"],
        "WORKSPACE_OPERATION_UNCONFIRMED"
    );
    assert_eq!(existing(&n, "COMPLETED").unwrap()["status"], "COMPLETED");
}

#[tokio::test]
async fn streaming_zstd_handles_truncation_dedup_and_invalid_digests() {
    let (_dir, n, base, http) = fixture().await;
    n.put("tasks", "task", &json!({"cold":true})).unwrap();
    let raw = vec![42; 3 << 20];
    let hash = sha(&raw);
    let url = format!("{base}/files/task/objects/{hash}");
    let packed = zstd::stream::encode_all(raw.as_slice(), 1).unwrap();
    for _ in 0..2 {
        let response = http
            .put(&url)
            .bearer_auth(&n.cfg.token)
            .header("Content-Encoding", "zstd")
            .body(packed.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.json::<Value>().await.unwrap()["size"], raw.len());
    }
    let bad = http
        .put(&url)
        .bearer_auth(&n.cfg.token)
        .header("Content-Encoding", "zstd")
        .body(packed[..packed.len() / 2].to_vec())
        .send()
        .await
        .unwrap();
    assert!(!bad.status().is_success());
    let response = http
        .get(&url)
        .bearer_auth(&n.cfg.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap(), raw);
    assert_eq!(
        std::fs::read_dir(n.root.join("transfers")).unwrap().count(),
        0
    );
}
