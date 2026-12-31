//! End-to-end integration tests: two real engine instances talking over the
//! actual network protocol (TCP and QUIC loopback), both sync directions,
//! pairing, permission enforcement, path-traversal attempts and resume.

use std::fs;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::net::TcpListener;
use janus_remote::identity::Identity;
use janus_remote::pairing::PairingManager;
use janus_remote::permissions::{Access, Shares};
use janus_remote::session::{serve_connection, Client, HostContext};
use janus_remote::transport;

/// Build a host context with one share, an active pairing code, and return it.
fn make_host(share_name: &str, root: std::path::PathBuf, access: Access) -> (Arc<HostContext>, String) {
    let id = Identity::generate();
    let mut ctx = HostContext::new(id, "TestHost".into());
    ctx.shares.get_mut().add(share_name, root, access);
    let ctx = Arc::new(ctx);
    let code = ctx.pairing.start();
    (ctx, code)
}

async fn spawn_tcp_host(ctx: Arc<HostContext>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let _ = transport::tcp::serve(listener, ctx).await;
    });
    addr
}

#[tokio::test]
async fn pairing_then_pull_sync_over_tcp() {
    let host_dir = tempdir().unwrap();
    fs::create_dir_all(host_dir.path().join("sub")).unwrap();
    fs::write(host_dir.path().join("a.txt"), b"hello from host").unwrap();
    fs::write(host_dir.path().join("sub/b.bin"), vec![42u8; 100_000]).unwrap();

    let (ctx, code) = make_host("docs", host_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "TestClient").await.unwrap();
    assert!(!client.trusted, "fresh client should be untrusted");

    client.pair(&code).await.unwrap();
    assert!(client.trusted);

    let shares = client.list_shares().await.unwrap();
    assert_eq!(shares.len(), 1);
    assert_eq!(shares[0].name, "docs");

    let (snap, complete) = client.scan("docs", false).await.unwrap();
    assert!(complete);
    assert!(snap.entries.contains_key("a.txt"));
    assert!(snap.entries.contains_key("sub/b.bin"));

    // Pull both files to a local destination.
    let local = tempdir().unwrap();
    client.get_file("docs", "a.txt", &local.path().join("a.txt")).await.unwrap();
    client.get_file("docs", "sub/b.bin", &local.path().join("sub/b.bin")).await.unwrap();

    assert_eq!(fs::read(local.path().join("a.txt")).unwrap(), b"hello from host");
    assert_eq!(fs::read(local.path().join("sub/b.bin")).unwrap(), vec![42u8; 100_000]);
}

#[tokio::test]
async fn untrusted_client_cannot_access() {
    let host_dir = tempdir().unwrap();
    fs::write(host_dir.path().join("secret.txt"), b"nope").unwrap();
    let (ctx, _code) = make_host("docs", host_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "Intruder").await.unwrap();
    // Without pairing, listing shares must fail.
    assert!(client.list_shares().await.is_err());
}

#[tokio::test]
async fn wrong_pairing_code_is_rejected() {
    let host_dir = tempdir().unwrap();
    let (ctx, _code) = make_host("docs", host_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "Guesser").await.unwrap();
    assert!(client.pair("00000000").await.is_err());
}

#[tokio::test]
async fn push_to_readwrite_then_blocked_on_readonly() {
    // read-write share: push should succeed
    let rw_dir = tempdir().unwrap();
    let (ctx, code) = make_host("rw", rw_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "Pusher").await.unwrap();
    client.pair(&code).await.unwrap();

    let local = tempdir().unwrap();
    fs::write(local.path().join("up.txt"), b"uploaded content").unwrap();
    client.put_file("rw", "up.txt", &local.path().join("up.txt")).await.unwrap();
    assert_eq!(fs::read(rw_dir.path().join("up.txt")).unwrap(), b"uploaded content");

    // read-only share: push must be rejected
    let ro_dir = tempdir().unwrap();
    let (ctx2, code2) = make_host("ro", ro_dir.path().to_path_buf(), Access::ReadOnly);
    let addr2 = spawn_tcp_host(ctx2).await;
    let stream2 = transport::tcp::connect(&addr2).await.unwrap();
    let mut client2 = Client::connect(stream2, &client_id, "Pusher").await.unwrap();
    client2.pair(&code2).await.unwrap();
    fs::write(local.path().join("x.txt"), b"x").unwrap();
    assert!(client2.put_file("ro", "x.txt", &local.path().join("x.txt")).await.is_err());
}

#[tokio::test]
async fn path_traversal_blocked_over_wire() {
    let host_dir = tempdir().unwrap();
    fs::write(host_dir.path().join("ok.txt"), b"ok").unwrap();
    let (ctx, code) = make_host("docs", host_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "Attacker").await.unwrap();
    client.pair(&code).await.unwrap();

    let local = tempdir().unwrap();
    // Attempt to read outside the share.
    let r = client.get_file("docs", "../../../../etc/passwd", &local.path().join("stolen")).await;
    assert!(r.is_err(), "traversal read must be rejected");
    assert!(!local.path().join("stolen").exists());
}

#[tokio::test]
async fn resume_interrupted_download() {
    // Large file so we can simulate a partial.
    let host_dir = tempdir().unwrap();
    let payload: Vec<u8> = (0..500_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(host_dir.path().join("big.bin"), &payload).unwrap();
    let (ctx, code) = make_host("docs", host_dir.path().to_path_buf(), Access::ReadWrite);
    let addr = spawn_tcp_host(ctx).await;

    let client_id = Identity::generate();
    let local = tempdir().unwrap();
    let dest = local.path().join("big.bin");
    // Pre-seed a partial file to exercise the resume/offset path.
    let partial = dest.with_extension("janus-partial");
    fs::write(&partial, &payload[..120_000]).unwrap();

    let stream = transport::tcp::connect(&addr).await.unwrap();
    let mut client = Client::connect(stream, &client_id, "Resumer").await.unwrap();
    client.pair(&code).await.unwrap();
    let written = client.get_file("docs", "big.bin", &dest).await.unwrap();
    assert_eq!(written, payload.len() as u64);
    assert_eq!(fs::read(&dest).unwrap(), payload, "resumed file must match and verify integrity");
}

#[tokio::test]
async fn full_bidirectional_sync_over_quic() {
    // Host A shares a folder; client B pulls A->B, then pushes B->A (both ways).
    let host_dir = tempdir().unwrap();
    fs::write(host_dir.path().join("from_host.txt"), b"host data").unwrap();

    let id = Identity::generate();
    let mut ctx = HostContext::new(id, "QuicHost".into());
    ctx.shares.get_mut().add("share", host_dir.path().to_path_buf(), Access::ReadWrite);
    let ctx = Arc::new(ctx);
    let code = ctx.pairing.start();

    // QUIC server
    let server_ep = transport::quic::server_endpoint("127.0.0.1:0".parse().unwrap()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let serve_ctx = ctx.clone();
    tokio::spawn(async move {
        loop {
            match transport::quic::accept_bi(&server_ep).await {
                Ok(bi) => {
                    let ctx = serve_ctx.clone();
                    tokio::spawn(async move {
                        let _ = serve_connection(bi, ctx).await;
                    });
                }
                Err(_) => break,
            }
        }
    });

    // QUIC client
    let client_ep = transport::quic::client_endpoint().unwrap();
    let bi = transport::quic::connect_bi(&client_ep, server_addr).await.unwrap();
    let client_id = Identity::generate();
    let mut client = Client::connect(bi, &client_id, "QuicClient").await.unwrap();
    client.pair(&code).await.unwrap();

    // A -> B
    let local = tempdir().unwrap();
    client.get_file("share", "from_host.txt", &local.path().join("from_host.txt")).await.unwrap();
    assert_eq!(fs::read(local.path().join("from_host.txt")).unwrap(), b"host data");

    // B -> A
    fs::write(local.path().join("from_client.txt"), b"client data").unwrap();
    client.put_file("share", "from_client.txt", &local.path().join("from_client.txt")).await.unwrap();
    assert_eq!(fs::read(host_dir.path().join("from_client.txt")).unwrap(), b"client data");
}
