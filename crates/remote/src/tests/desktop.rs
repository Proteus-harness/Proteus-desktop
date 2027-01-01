//! The outgoing Desktop code (including its worker and stream lifecycle)
//! against the unmodified listener, temporary registry and synthetic Core.
use super::*;
use crate::outbound::{Failure, Query, Reply, Ticket};

fn ticket(service: &Service) -> Ticket {
    let link = service.status().invitation.unwrap().link.clone();
    Ticket::parse(link).unwrap()
}

fn localhost(server: &Endpoint) -> std::net::SocketAddr {
    *server
        .addr()
        .ip_addrs()
        .find(|ip| ip.is_ipv4() && ip.ip().is_loopback())
        .unwrap()
}

#[test]
fn only_desktop_invitations_and_known_relays_are_accepted() {
    let peer = iroh::SecretKey::from_bytes(&[3; 32]).public();
    let base = format!("proteus://pair?v=1&peer={peer}&code={}", "a".repeat(64));
    let relay = "&relay=https%3A%2F%2Feuw1-1.relay.iroh.network.%2F";
    assert_eq!(
        Ticket::parse(format!(" {base}{relay}\n")).unwrap().host(),
        peer.to_string()
    );
    for suffix in [
        "a",
        "#",
        "&v=1",
        "&peer=other",
        "&code=x",
        "&port=1234",
        "&relay=",
        "&relay=http://relay.iroh.network/",
        "&relay=https://127.0.0.1/",
        "&relay=https://user@relay.iroh.link/",
        "&relay=https://relay.iroh.link.bad/",
        "&relay=https://relay.iroh.computer/rpc",
        "&relay=https://relay.iroh.network:8080/",
    ] {
        assert!(matches!(
            Ticket::parse(format!("{base}{suffix}")),
            Err(Failure::Invitation)
        ));
    }
    assert!(Ticket::parse(base.replace("v=1", "v=2")).is_err());
    assert!(Ticket::parse(base.replace("proteus://", "https://")).is_err());
    assert!(Ticket::parse(format!("{base}{relay}{relay}")).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outbound_lists_reads_sends_only_to_open_chat_and_forgets() {
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), true).await;
    let client = ticket(&service).loopback(localhost(&server)).await.unwrap();
    assert!(service.status().invitation.is_none());
    assert_eq!(service.status().devices[0].name, "Proteus Desktop");
    let send = |chat: &str, text: &str| Query::Send {
        chat: chat.into(),
        text: text.into(),
    };
    let read = || Query::Read(CHAT.into());
    let stale = Some(Failure::Host(Error::Stale));
    assert_eq!(client.query(read()).await.err(), stale);
    let Reply::Chats(chats) = client.query(Query::List).await.unwrap() else {
        panic!()
    };
    assert_eq!(chats[0].id, CHAT);
    assert_eq!(client.query(send(CHAT, "Проба")).await.err(), stale);
    let Reply::Snapshot(initial) = client.query(read()).await.unwrap() else {
        panic!()
    };
    assert_eq!(initial.chat, CHAT);
    assert_eq!(initial.messages[0].id, "row-5");
    viewer_count(&fixture, 0).await;
    assert_eq!(client.query(send("another", "Проба")).await.err(), stale);
    for text in ["я".repeat(MAX_TEXT / 2 + 1), "\0".repeat(MAX_TEXT)] {
        assert_eq!(
            client.query(send(CHAT, &text)).await.err(),
            Some(Failure::Host(Error::TooLarge))
        );
    }
    assert!(matches!(
        client.query(send(CHAT, "Проба")).await,
        Ok(Reply::Sent)
    ));
    let Reply::Snapshot(updated) = client.query(read()).await.unwrap() else {
        panic!()
    };
    assert_eq!(updated.messages[1].text, "Проба");
    assert!(!updated.requests.is_empty());
    client.query(Query::List).await.unwrap();
    assert_eq!(client.query(send(CHAT, "Проба")).await.err(), stale);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    viewer_count(&fixture, 0).await;
    drop(client);
    timeout(Duration::from_secs(5), async {
        while !service.status().devices.is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(service);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outbound_honors_cancelled_invitation_and_host_revocation() {
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), true).await;
    let address = localhost(&server);
    let expired = ticket(&service);
    service.cancel_invitation();
    assert_eq!(
        expired.loopback(address).await.err(),
        Some(Failure::Host(Error::Expired))
    );
    service.issue_invitation().unwrap();
    let client = ticket(&service).loopback(address).await.unwrap();
    client.query(Query::List).await.unwrap();
    client.query(Query::Read(CHAT.into())).await.unwrap();
    let id = service.status().devices[0].id.clone();
    let devices = service.devices();
    tokio::task::spawn_blocking(move || devices.revoke(&id))
        .await
        .unwrap()
        .unwrap();
    assert!(
        client
            .query(Query::Send {
                chat: CHAT.into(),
                text: "Проба".into()
            })
            .await
            .is_err()
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    drop(client);
    drop(service);
    server.close().await;
}
