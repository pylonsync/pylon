//! Change events cross machines with `encrypted()` fields sealed. The
//! Postgres bus stores each envelope in `_pylon_cluster_outbox` and the
//! relay bus in Durable Object storage, so an event leaves this machine
//! as [`Runtime::seal_event`] writes it to the change log, and a peer
//! opens it ([`Runtime::open_logged_event`]) before it logs or delivers it.
//!
//! A sealed event travels as a [`SEALED_CHANGE`] envelope. A machine on
//! an earlier release ignores that kind, so during a rolling deploy it
//! never takes ciphertext for a field value; it reads those events from
//! the shared change log.

use std::sync::{Arc, Weak};

use pylon_cluster::{ClusterBus, Envelope, SubscriberHandler};

use crate::Runtime;

/// The envelope kind of a change event with sealed fields.
pub const SEALED_CHANGE: &str = "change-sealed";

pub struct SealingBus {
    inner: Arc<dyn ClusterBus>,
    /// Weak: the bus must not keep the runtime alive.
    runtime: Weak<Runtime>,
}

impl SealingBus {
    /// `inner` itself when no entity has encrypted fields: nothing to seal.
    pub fn wrap(inner: Arc<dyn ClusterBus>, runtime: &Arc<Runtime>) -> Arc<dyn ClusterBus> {
        if !runtime.has_encrypted_fields() {
            return inner;
        }
        Arc::new(Self {
            inner,
            runtime: Arc::downgrade(runtime),
        })
    }

    /// What to send for `envelope`: a change of an entity with encrypted
    /// fields goes sealed, or not at all when it cannot be sealed (peers
    /// read it from the shared change log).
    fn outgoing(&self, envelope: &Envelope) -> Outgoing {
        let Some(runtime) = self.runtime.upgrade() else {
            return Outgoing::Withheld;
        };
        if !carries_sealed_fields(&runtime, envelope) {
            return Outgoing::AsIs;
        }
        let Some(mut event) = envelope.as_change() else {
            return Outgoing::Withheld;
        };
        match runtime.seal_event(&mut event) {
            Ok(()) => Outgoing::Sealed(Envelope {
                kind: SEALED_CHANGE.to_string(),
                ..Envelope::change(&envelope.instance_id, &event)
            }),
            Err(e) => {
                tracing::error!(
                    "[cluster] change {} of {} not sent: {}",
                    event.seq,
                    event.entity,
                    e.message
                );
                Outgoing::Withheld
            }
        }
    }
}

/// Whether `envelope` is a change (sealed or not) of an entity with
/// encrypted fields, read without decoding the event.
fn carries_sealed_fields(runtime: &Runtime, envelope: &Envelope) -> bool {
    (envelope.kind == "change" || envelope.kind == SEALED_CHANGE)
        && envelope
            .payload
            .get("entity")
            .and_then(|v| v.as_str())
            .is_some_and(|entity| runtime.seals_entity(entity))
}

enum Outgoing {
    AsIs,
    Sealed(Envelope),
    Withheld,
}

impl ClusterBus for SealingBus {
    fn publish(&self, envelope: &Envelope) {
        match self.outgoing(envelope) {
            Outgoing::AsIs => self.inner.publish(envelope),
            Outgoing::Sealed(sealed) => self.inner.publish(&sealed),
            Outgoing::Withheld => {}
        }
    }

    fn try_publish(&self, envelope: &Envelope) -> bool {
        match self.outgoing(envelope) {
            Outgoing::AsIs => self.inner.try_publish(envelope),
            Outgoing::Sealed(sealed) => self.inner.try_publish(&sealed),
            Outgoing::Withheld => false,
        }
    }

    fn subscribe(&self, handler: SubscriberHandler) {
        let runtime = self.runtime.clone();
        self.inner.subscribe(Arc::new(move |envelope: Envelope| {
            let Some(runtime) = runtime.upgrade() else {
                return;
            };
            if !carries_sealed_fields(&runtime, &envelope) {
                return handler(envelope);
            }
            let Ok(event) = serde_json::from_value::<pylon_sync::ChangeEvent>(envelope.payload)
            else {
                return;
            };
            // An event that does not open is not delivered: read rules
            // would run on ciphertext. Clients get it from the change log.
            if let Some(event) = runtime.open_logged_event(event) {
                handler(Envelope::change(&envelope.instance_id, &event));
            }
        }));
    }

    fn instance_id(&self) -> &str {
        self.inner.instance_id()
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Delivers each published envelope to its subscribers, as a
    /// transport between two machines would, and keeps what it carried.
    #[derive(Default)]
    struct Wire {
        carried: Mutex<Vec<Envelope>>,
        handlers: Mutex<Vec<SubscriberHandler>>,
    }

    impl ClusterBus for Wire {
        fn publish(&self, envelope: &Envelope) {
            self.carried.lock().unwrap().push(envelope.clone());
            for handler in self.handlers.lock().unwrap().iter() {
                handler(envelope.clone());
            }
        }
        fn subscribe(&self, handler: SubscriberHandler) {
            self.handlers.lock().unwrap().push(handler);
        }
        fn instance_id(&self) -> &str {
            "a"
        }
    }

    fn runtime() -> Arc<Runtime> {
        let field = |name: &str, encrypted: bool| pylon_kernel::ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: encrypted,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
            nullable: false,
        };
        let manifest = pylon_kernel::AppManifest {
            manifest_version: 1,
            name: "sealing-bus".into(),
            version: "1".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Customer".into(),
                fields: vec![field("name", false), field("ssn", true)],
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut rt = Runtime::in_memory(manifest).unwrap();
        rt.encryption_key = Some(
            crate::encryption::EncryptionKey::from_raw(
                "5555555555555555555555555555555555555555555555555555555555555555",
            )
            .unwrap(),
        );
        Arc::new(rt)
    }

    fn change(entity: &str, ssn: &str) -> Envelope {
        Envelope::change(
            "a",
            &pylon_sync::ChangeEvent {
                seq: 7,
                entity: entity.into(),
                row_id: "c1".into(),
                kind: pylon_sync::ChangeKind::Insert,
                data: Some(serde_json::json!({ "id": "c1", "name": "Ann", "ssn": ssn })),
                prev_data: None,
                timestamp: "2026-12-12T00:00:00Z".into(),
            },
        )
    }

    #[test]
    fn encrypted_fields_cross_the_bus_sealed_and_arrive_open() {
        let rt = runtime();
        let wire = Arc::new(Wire::default());
        let bus = SealingBus::wrap(wire.clone(), &rt);
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        bus.subscribe(Arc::new(move |envelope: Envelope| {
            sink.lock().unwrap().push(envelope)
        }));

        bus.publish(&change("Customer", "123-45-6789"));
        assert_eq!(wire.carried.lock().unwrap()[0].kind, SEALED_CHANGE);
        // A machine on an earlier release decodes changes with `as_change`,
        // which does not take this kind.
        assert!(wire.carried.lock().unwrap()[0].as_change().is_none());
        let carried = wire.carried.lock().unwrap()[0].payload.to_string();
        assert!(!carried.contains("123-45-6789"), "{carried}");
        assert!(carried.contains("enc:v2:"), "{carried}");
        assert!(carried.contains("Ann"), "{carried}");
        // Subscribers get an ordinary change envelope.
        let event = received.lock().unwrap()[0].as_change().unwrap();
        assert_eq!(event.data.unwrap()["ssn"], "123-45-6789");

        // Other entities and other envelopes pass as they are.
        bus.publish(&change("Other", "plain"));
        let presence = Envelope::presence("a", serde_json::json!({ "x": 1 }));
        bus.publish(&presence);
        let carried = wire.carried.lock().unwrap();
        assert!(carried[1].payload.to_string().contains("plain"));
        assert_eq!(carried[2].payload, presence.payload);
        assert_eq!(received.lock().unwrap().len(), 3);
    }

    /// An event that does not open on the receiving machine is not
    /// delivered there: read rules would run on ciphertext.
    #[test]
    fn an_event_that_does_not_open_is_not_delivered() {
        let rt = runtime();
        let wire = Arc::new(Wire::default());
        let bus = SealingBus::wrap(wire.clone(), &rt);
        let received = Arc::new(Mutex::new(0));
        let count = received.clone();
        bus.subscribe(Arc::new(move |_| *count.lock().unwrap() += 1));
        // Sealed by a machine with another key.
        let mut sealed = change("Customer", "enc:v2:other:AAAA:BBBB");
        sealed.kind = SEALED_CHANGE.into();
        wire.publish(&sealed);
        assert_eq!(*received.lock().unwrap(), 0);
    }
}
