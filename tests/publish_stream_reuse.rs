// (C) Copyright 2024- ECMWF and individual contributors.
//
// This software is licensed under the terms of the Apache Licence Version 2.0
// which can be obtained at http://www.apache.org/licenses/LICENSE-2.0.
// In applying this licence, ECMWF does not waive the privileges and immunities
// granted to it by virtue of its status as an intergovernmental organisation nor
// does it submit to any jurisdiction.

//! Publishing ensures a stream on its first publish per topic base and then
//! reuses it. These tests check that reuse skips the stream lookup, and that
//! publishing still recovers when the stream is deleted or rebound outside
//! Aviso.

#[path = "common/nats.rs"]
mod nats;

use aviso_server::configuration::{NotificationBackendSettings, Settings};
use aviso_server::notification_backend::NotificationBackend;
use aviso_server::notification_backend::jetstream::{JetStreamBackend, JetStreamConfig};
use futures::StreamExt;
use nats::{nats_tests_enabled, nats_url};
use std::time::Duration;

async fn backend() -> JetStreamBackend {
    let global: Settings = serde_json::from_value(serde_json::json!({
        "application": { "host": "127.0.0.1", "port": 8000 },
        "notification_backend": { "kind": "jetstream" }
    }))
    .unwrap();
    global.init_global_config();
    let settings: NotificationBackendSettings = serde_json::from_value(serde_json::json!({
        "kind": "jetstream",
        "jetstream": { "nats_url": nats_url(), "max_reconnect_attempts": 1 }
    }))
    .unwrap();
    JetStreamBackend::new(JetStreamConfig::from_backend_settings(&settings).unwrap())
        .await
        .unwrap()
}

fn unique_base() -> String {
    format!("reuse_{}", uuid::Uuid::new_v4().simple())
}

/// Counts the JetStream API requests about one stream: lookups, creations and
/// updates. Requests about other streams are not counted, so tests running at
/// the same time do not disturb the count.
struct StreamRequests {
    subscriber: async_nats::Subscriber,
}

impl StreamRequests {
    async fn watch(backend: &JetStreamBackend, stream_name: &str) -> Self {
        let subscriber = backend
            .client
            .subscribe(format!("$JS.API.STREAM.*.{stream_name}"))
            .await
            .unwrap();
        // The subscription must be registered before the requests it counts.
        backend.client.flush().await.unwrap();
        Self { subscriber }
    }

    /// Requests seen since the last call; waits briefly for any in flight.
    async fn count(&mut self) -> usize {
        let mut count = 0;
        while tokio::time::timeout(Duration::from_millis(300), self.subscriber.next())
            .await
            .is_ok_and(|message| message.is_some())
        {
            count += 1;
        }
        count
    }
}

async fn stream_state(
    backend: &JetStreamBackend,
    stream_name: &str,
) -> async_nats::jetstream::stream::Info {
    let mut stream = backend.jetstream.get_stream(stream_name).await.unwrap();
    stream.info().await.unwrap().clone()
}

#[tokio::test]
async fn later_publishes_skip_the_stream_lookup() {
    if !nats_tests_enabled() {
        return;
    }
    let backend = backend().await;
    let base = unique_base();
    let first = format!("{base}.first");
    backend.put_messages(&first, "{}".into()).await.unwrap();
    let stream_name = backend.ensure_stream_for_topic(&first).await.unwrap();

    let mut requests = StreamRequests::watch(&backend, &stream_name).await;
    for index in 0..20 {
        backend
            .put_messages(&format!("{base}.{index}"), "{}".into())
            .await
            .unwrap();
    }
    assert_eq!(
        requests.count().await,
        0,
        "later publishes must not look the stream up"
    );
    assert_eq!(
        stream_state(&backend, &stream_name).await.state.messages,
        21
    );

    // The counter sees a lookup when there is one.
    backend.ensure_stream_for_topic(&first).await.unwrap();
    assert!(requests.count().await > 0, "the counter must see lookups");
}

#[tokio::test]
async fn publishing_recreates_a_stream_deleted_outside_aviso() {
    if !nats_tests_enabled() {
        return;
    }
    let backend = backend().await;
    let base = unique_base();
    let topic = format!("{base}.one");
    backend.put_messages(&topic, "{}".into()).await.unwrap();
    let stream_name = backend.ensure_stream_for_topic(&topic).await.unwrap();

    backend.jetstream.delete_stream(&stream_name).await.unwrap();
    backend
        .put_messages(&topic, "{\"after\":true}".into())
        .await
        .expect("publish must recreate the deleted stream");

    let info = stream_state(&backend, &stream_name).await;
    // A fresh stream: sequence 1 is its only write, so it was stored once.
    assert_eq!(info.state.messages, 1);
    assert_eq!(
        info.state.last_sequence, 1,
        "the notification was stored once"
    );
    let stream = backend.jetstream.get_stream(&stream_name).await.unwrap();
    let message = stream
        .get_last_raw_message_by_subject(&topic)
        .await
        .unwrap();
    assert_eq!(&message.payload[..], b"{\"after\":true}");
}

#[tokio::test]
async fn publishing_rebinds_a_stream_whose_subjects_changed() {
    if !nats_tests_enabled() {
        return;
    }
    let backend = backend().await;
    let base = unique_base();
    let topic = format!("{base}.one");
    backend.put_messages(&topic, "{}".into()).await.unwrap();
    let stream_name = backend.ensure_stream_for_topic(&topic).await.unwrap();

    let mut config = stream_state(&backend, &stream_name).await.config;
    let original_subjects = config.subjects.clone();
    config.subjects = vec![format!("{base}_elsewhere.>")];
    backend.jetstream.update_stream(&config).await.unwrap();

    backend
        .put_messages(&format!("{base}.two"), "{}".into())
        .await
        .expect("publish must restore the stream's subjects");

    let info = stream_state(&backend, &stream_name).await;
    assert_eq!(info.config.subjects, original_subjects);
    assert_eq!(info.state.messages, 2);
    assert_eq!(
        info.state.last_sequence, 2,
        "the notification was stored once"
    );
}

#[tokio::test]
async fn other_publish_errors_are_not_retried() {
    if !nats_tests_enabled() {
        return;
    }
    let backend = backend().await;
    let base = unique_base();
    let topic = format!("{base}.one");
    backend.put_messages(&topic, "{}".into()).await.unwrap();
    let stream_name = backend.ensure_stream_for_topic(&topic).await.unwrap();

    // Over the broker's limit: rejected, and not because a stream is missing.
    let max_payload = backend.client.server_info().max_payload;
    let too_large = format!("\"{}\"", "x".repeat(max_payload));
    let mut requests = StreamRequests::watch(&backend, &stream_name).await;
    let error = backend
        .put_messages(&format!("{base}.two"), too_large)
        .await
        .expect_err("an oversized notification must be rejected");
    assert!(
        !format!("{error:#}").contains("no stream found"),
        "unexpected error: {error:#}"
    );
    // The retry path ensures the stream again, which would show as a lookup.
    assert_eq!(
        requests.count().await,
        0,
        "the error must not trigger the retry"
    );
    assert_eq!(
        stream_state(&backend, &stream_name)
            .await
            .state
            .last_sequence,
        1
    );

    // Discard this test's own lookups above before counting again.
    requests.count().await;

    // The stream stays remembered: the next publish needs no lookup.
    backend
        .put_messages(&format!("{base}.three"), "{}".into())
        .await
        .unwrap();
    assert_eq!(requests.count().await, 0);
    assert_eq!(
        stream_state(&backend, &stream_name)
            .await
            .state
            .last_sequence,
        2
    );
}

#[tokio::test]
async fn concurrent_first_publishes_all_succeed() {
    if !nats_tests_enabled() {
        return;
    }
    let backend = backend().await;
    let base = unique_base();
    let publishes = (0..50).map(|index| {
        let backend = backend.clone();
        let topic = format!("{base}.{index}");
        async move { backend.put_messages(&topic, "{}".into()).await }
    });
    for result in futures::future::join_all(publishes).await {
        result.unwrap();
    }
    let stream_name = backend
        .ensure_stream_for_topic(&format!("{base}.x"))
        .await
        .unwrap();
    let info = stream_state(&backend, &stream_name).await;
    assert_eq!(info.state.messages, 50);
    assert_eq!(info.state.last_sequence, 50, "each was stored once");
}
