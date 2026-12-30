//! End-to-end test for `field.encrypted()`.
//!
//! Verifies that with `PYLON_ENCRYPTION_KEY` set + a manifest field
//! marked `encrypted: true`, inserts encrypt the value before the
//! storage backend sees it (raw SQL inspection shows ciphertext)
//! AND reads decrypt transparently (Runtime::get_by_id returns the
//! original plaintext).
//!
//! Threat model under test: an attacker with read access to the
//! SQLite file (DB dump, hot copy, backup) sees only ciphertext for
//! encrypted fields. The Runtime API surfaces plaintext to
//! authorized callers.

use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};
use pylon_runtime::Runtime;
use serde_json::json;
use std::sync::Mutex;

// Tests in this file mutate `PYLON_ENCRYPTION_KEY` env. Cargo runs
// integration tests in parallel by default, and `std::env::set_var`
// is process-wide. Serialize via a Mutex so the key isn't
// concurrently swapped while a Runtime is being constructed.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn manifest_with_encrypted_ssn() -> AppManifest {
    AppManifest {
        required_env: Vec::new(),
        build: Default::default(),
        shards: Vec::new(),
        services: Vec::new(),
        offline: None,
        manifest_version: 1,
        name: "encryption-e2e".into(),
        version: "0.1.0".into(),
        entities: vec![ManifestEntity {
            name: "Customer".into(),
            fields: vec![
                ManifestField {
                    name: "name".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
                ManifestField {
                    name: "ssn".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: true,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: true,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                },
            ],
            indexes: vec![],
            relations: vec![],
            search: None,
            crdt: false,
            sync: true,
            ..Default::default()
        }],
        routes: vec![],
        queries: vec![],
        actions: vec![],
        policies: vec![],
        auth: Default::default(),
        llm: Default::default(),
        connections: vec![],
        crons: vec![],
        fonts: vec![],
    }
}

/// Set the encryption key env, run a closure, then clear it.
/// Serialized through `ENV_LOCK` so parallel tests don't swap the
/// env mid-construction.
fn with_encryption_key<F: FnOnce() -> R, R>(f: F) -> R {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::env::set_var(
        "PYLON_ENCRYPTION_KEY",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    );
    let result = f();
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    result
}

#[test]
fn round_trip_encrypts_at_rest_and_decrypts_on_read() {
    let result = with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        // Use a 40-char hex id (Runtime::insert validates this).
        let id = "abcd1234ef567890abcd1234ef567890abcd1234";
        rt.insert(
            "Customer",
            &json!({
                "id": id,
                "name": "Alice",
                "ssn": "111-22-3333",
            }),
        )
        .unwrap();

        // Read via the public Runtime API — value should be plaintext.
        let row = rt.get_by_id("Customer", id).unwrap().unwrap();
        assert_eq!(row["ssn"], "111-22-3333", "API read returns plaintext");
        assert_eq!(row["name"], "Alice");

        // Codex P1: every public API decrypts, so we can't prove the
        // bytes on disk are ciphertext just by calling the API. Open
        // a raw rusqlite connection and SELECT the ssn column to
        // confirm the storage layer holds the `enc:v2:` wire format.
        // This is the LOAD-BEARING assertion that the feature
        // actually does anything.
        let raw_via_api = rt.list("Customer").unwrap();
        assert_eq!(raw_via_api[0]["ssn"], "111-22-3333"); // API: plaintext

        // Now read straight from the runtime's internal connection —
        // bypasses every encryption layer.
        let conn = rt.lock_conn_pub().unwrap();
        let mut stmt = conn
            .prepare("SELECT ssn FROM Customer WHERE id = ?1")
            .unwrap();
        let raw_ssn: String = stmt.query_row([id], |r| r.get(0)).unwrap();
        assert!(
            raw_ssn.starts_with("enc:v2:"),
            "Storage layer must hold ciphertext, not plaintext. Got: {raw_ssn}"
        );
        assert_ne!(raw_ssn, "111-22-3333", "Plaintext leaked to disk!");
    });
    let _ = result;
}

#[test]
fn encrypted_field_unreadable_without_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Ensure no key is set for this test.
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
    let id = "11223344556677889900aabbccddeeff11223344";
    let res = rt.insert(
        "Customer",
        &json!({"id": id, "name": "Bob", "ssn": "999-88-7777"}),
    );
    let err = match res {
        Ok(_) => panic!("insert with encrypted field must require the key"),
        Err(e) => e,
    };
    assert_eq!(err.code, "ENCRYPTION_NOT_CONFIGURED");
}

#[test]
fn unencrypted_entity_works_without_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    // Manifest with NO encrypted fields — no key needed.
    let mut m = manifest_with_encrypted_ssn();
    for f in m.entities[0].fields.iter_mut() {
        // Also drop serverOnly since validation no longer requires it
        // for non-encrypted fields.
        f.encrypted = false;
    }
    let rt = Runtime::in_memory(m).unwrap();
    let id = "22334455667788990011aabbccddeeff22334455";
    rt.insert(
        "Customer",
        &json!({"id": id, "name": "Carol", "ssn": "no-secret"}),
    )
    .unwrap();
    let row = rt.get_by_id("Customer", id).unwrap().unwrap();
    assert_eq!(row["ssn"], "no-secret");
}

#[test]
fn list_after_decrypts_too() {
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let id1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let id2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        rt.insert(
            "Customer",
            &json!({"id": id1, "name": "A", "ssn": "secret-a"}),
        )
        .unwrap();
        rt.insert(
            "Customer",
            &json!({"id": id2, "name": "B", "ssn": "secret-b"}),
        )
        .unwrap();
        let rows = rt.list_after("Customer", None, 10).unwrap();
        assert_eq!(rows.len(), 2);
        for row in &rows {
            let ssn = row["ssn"].as_str().unwrap();
            assert!(ssn == "secret-a" || ssn == "secret-b");
        }
    });
}

#[test]
fn manifest_validation_rejects_encrypted_on_non_string() {
    // Codex P1: encrypted() must only be allowed on string/richtext.
    // An int/datetime/float column can't hold the base64 wire format.
    let mut m = manifest_with_encrypted_ssn();
    m.entities[0].fields[1].field_type = "int".into();
    let err = match Runtime::in_memory(m) {
        Ok(_) => panic!("expected manifest validation to fail"),
        Err(e) => e,
    };
    assert_eq!(err.code, "ENCRYPTION_MANIFEST_INVALID");
    assert!(err.message.contains("requires field type"));
}

#[test]
fn manifest_validation_rejects_encrypted_unique() {
    // Codex P1: unique() + encrypted() is a silent correctness
    // regression — random nonce makes the unique constraint a no-op.
    let mut m = manifest_with_encrypted_ssn();
    m.entities[0].fields[1].unique = true;
    let err = match Runtime::in_memory(m) {
        Ok(_) => panic!("expected manifest validation to fail"),
        Err(e) => e,
    };
    assert_eq!(err.code, "ENCRYPTION_MANIFEST_INVALID");
    assert!(err.message.contains("cannot combine with unique"));
}

#[test]
fn manifest_validation_rejects_encrypted_without_serverOnly() {
    // Codex P1: encrypted() without serverOnly() leaks plaintext over
    // every public wire surface. Refuse the manifest at boot.
    let mut m = manifest_with_encrypted_ssn();
    m.entities[0].fields[1].server_only = false;
    let err = match Runtime::in_memory(m) {
        Ok(_) => panic!("expected manifest validation to fail"),
        Err(e) => e,
    };
    assert_eq!(err.code, "ENCRYPTION_MANIFEST_INVALID");
    assert!(err.message.contains("requires serverOnly"));
}

#[test]
fn boot_fails_on_malformed_encryption_key() {
    // Codex P2: a typo'd PYLON_ENCRYPTION_KEY should fail BOOT, not
    // log a warning and ship a process that rejects every write.
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::env::set_var("PYLON_ENCRYPTION_KEY", "not-a-valid-key");
    let result = Runtime::in_memory(manifest_with_encrypted_ssn());
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    let err = match result {
        Ok(_) => panic!("expected boot to fail on malformed key"),
        Err(e) => e,
    };
    assert_eq!(err.code, "ENCRYPTION_KEY_INVALID");
}

#[test]
fn tx_store_path_encrypts() {
    // Codex P1: TxStore (action-handler write path) goes through
    // insert_with_conn / update_with_conn, NOT insert/update.
    // Without encrypting at this layer, every action handler that
    // writes an encrypted field lands plaintext.
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let id = "deadbeefcafe1234deadbeefcafe1234deadbeef";
        let conn = rt.lock_conn_pub().unwrap();
        // Write via the _with_conn path (what TxStore uses).
        rt.insert_with_conn(
            &conn,
            "Customer",
            &serde_json::json!({"id": id, "name": "TxAlice", "ssn": "tx-secret"}),
        )
        .unwrap();
        // Now SELECT raw and confirm ciphertext.
        let mut stmt = conn
            .prepare("SELECT ssn FROM Customer WHERE id = ?1")
            .unwrap();
        let raw_ssn: String = stmt.query_row([id], |r| r.get(0)).unwrap();
        assert!(
            raw_ssn.starts_with("enc:v2:"),
            "TxStore (insert_with_conn) must encrypt. Got plaintext: {raw_ssn}"
        );
        // And confirm the read-back via _with_conn decrypts.
        let row = rt
            .get_by_id_with_conn(&conn, "Customer", id)
            .unwrap()
            .unwrap();
        assert_eq!(row["ssn"], "tx-secret");
    });
}

#[test]
fn update_re_encrypts_field() {
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let id = "ccccccccccccccccccccccccccccccccccccccccc"[..40].to_string();
        rt.insert(
            "Customer",
            &json!({"id": id.clone(), "name": "D", "ssn": "old-ssn"}),
        )
        .unwrap();
        rt.update("Customer", &id, &json!({"ssn": "new-ssn"}))
            .unwrap();
        let row = rt.get_by_id("Customer", &id).unwrap().unwrap();
        assert_eq!(row["ssn"], "new-ssn");
    });
}

#[test]
fn a_value_copied_to_another_row_does_not_open_after_an_update() {
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let insert = |ssn: &str| {
            rt.insert("Customer", &json!({"name": "n", "ssn": ssn}))
                .unwrap()
        };
        let (a, b, c) = (insert("a-1"), insert("b-1"), insert("c-1"));
        rt.update("Customer", &a, &json!({"ssn": "a-2"})).unwrap();
        // One value written by an update, one by an insert without an id.
        for (from, plain) in [(&a, "a-2"), (&c, "c-1")] {
            let sealed = raw_ssn(&rt, from);
            rt.lock_conn_pub()
                .unwrap()
                .execute("UPDATE Customer SET ssn = ?1 WHERE id = ?2", [&sealed, &b])
                .unwrap();
            assert_ne!(rt.get_by_id("Customer", &b).unwrap().unwrap()["ssn"], plain);
            assert_eq!(
                rt.get_by_id("Customer", from).unwrap().unwrap()["ssn"],
                plain
            );
        }
    });
}

#[test]
fn rotation_binds_a_value_that_has_no_row_binding() {
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let id = rt
            .insert("Customer", &json!({"name": "n", "ssn": "x"}))
            .unwrap();
        // As a release without the row binding stored it.
        let key = pylon_runtime::encryption::EncryptionKey::from_env()
            .unwrap()
            .unwrap();
        let unbound = key.encrypt("old", "Customer", "ssn", None).unwrap();
        rt.lock_conn_pub()
            .unwrap()
            .execute("UPDATE Customer SET ssn = ?1", [&unbound])
            .unwrap();
        assert_eq!(
            rt.get_by_id("Customer", &id).unwrap().unwrap()["ssn"],
            "old"
        );
        assert_eq!(rt.rotate_encrypted_fields(10).unwrap().rotated, 1);
        let bound = raw_ssn(&rt, &id);
        assert!(key
            .decrypt(&bound, "Customer", "ssn", Some("other"))
            .is_err());
        assert_eq!(rt.rotate_encrypted_fields(10).unwrap().rotated, 0);
    });
}

#[test]
fn a_nul_character_is_refused_in_text_and_json() {
    with_encryption_key(|| {
        let rt = Runtime::in_memory(manifest_with_encrypted_ssn()).unwrap();
        let err = rt
            .insert("Customer", &json!({"name": "a\u{0}b", "ssn": "1"}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_TEXT");
        let id = rt
            .insert("Customer", &json!({"name": "ab", "ssn": "1"}))
            .unwrap();
        let err = rt
            .update("Customer", &id, &json!({"name": "a\u{0}b"}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_TEXT");
    });
}

const OLD_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NEW_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn raw_ssn(rt: &Runtime, id: &str) -> String {
    let conn = rt.lock_conn_pub().unwrap();
    let mut stmt = conn
        .prepare("SELECT ssn FROM Customer WHERE id = ?1")
        .unwrap();
    stmt.query_row([id], |r| r.get(0)).unwrap()
}

/// Open a file-backed runtime with the given current and previous keys.
fn open_with_keys(path: &str, current: &str, previous: &str) -> Runtime {
    std::env::set_var("PYLON_ENCRYPTION_KEY", current);
    if previous.is_empty() {
        std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
    } else {
        std::env::set_var("PYLON_ENCRYPTION_PREVIOUS_KEYS", previous);
    }
    let rt = Runtime::open(path, manifest_with_encrypted_ssn()).unwrap();
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
    rt
}

#[test]
fn key_rotation_reads_old_values_and_reencrypts_them_with_the_new_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!("pylon-rotate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.db");
    let path = path.to_str().unwrap();
    let ids = [
        "aaaa1234ef567890abcd1234ef567890abcd1234",
        "bbbb1234ef567890abcd1234ef567890abcd1234",
    ];

    // Written under the old key.
    {
        let rt = open_with_keys(path, OLD_KEY, "");
        for (i, id) in ids.iter().enumerate() {
            rt.insert(
                "Customer",
                &json!({ "id": id, "name": "n", "ssn": format!("ssn-{i}") }),
            )
            .unwrap();
        }
    }

    // Rotate: new current key, old key kept for reads.
    let old_id;
    let new_id;
    {
        let rt = open_with_keys(path, NEW_KEY, OLD_KEY);
        let key_ids: Vec<String> = raw_ssn(&rt, ids[0])
            .strip_prefix("enc:v2:")
            .unwrap()
            .split(':')
            .take(1)
            .map(str::to_string)
            .collect();
        old_id = key_ids[0].clone();
        // Reads still work before the pass.
        assert_eq!(
            rt.get_by_id("Customer", ids[0]).unwrap().unwrap()["ssn"],
            "ssn-0"
        );

        let report = rt.rotate_encrypted_fields(1).unwrap();
        assert_eq!(report.rotated, 2, "{report:?}");
        assert_eq!(report.failed, 0);
        new_id = raw_ssn(&rt, ids[0])
            .strip_prefix("enc:v2:")
            .unwrap()
            .split(':')
            .next()
            .unwrap()
            .to_string();
        assert_ne!(new_id, old_id);

        // A second pass has nothing left to do.
        let again = rt.rotate_encrypted_fields(10).unwrap();
        assert_eq!((again.rotated, again.failed), (0, 0));
    }

    // The old key is no longer needed.
    {
        let rt = open_with_keys(path, NEW_KEY, "");
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(
                rt.get_by_id("Customer", id).unwrap().unwrap()["ssn"],
                format!("ssn-{i}")
            );
            assert!(raw_ssn(&rt, id).starts_with(&format!("enc:v2:{new_id}:")));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn previous_keys_without_a_current_key_fail_boot() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    std::env::set_var("PYLON_ENCRYPTION_PREVIOUS_KEYS", OLD_KEY);
    let result = Runtime::in_memory(manifest_with_encrypted_ssn());
    std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
    assert!(result.is_err());
}

/// Log an insert and an update of `id` through one write transaction, and
/// return the published events.
fn log_insert_and_update(rt: &Runtime, id: &str) -> Vec<pylon_sync::ChangeEvent> {
    use pylon_http::DataStore;
    let mut published = Vec::new();
    rt.in_transaction(&mut |tx| {
        tx.insert(
            "Customer",
            &json!({"id": id, "name": "Log", "ssn": "first-ssn"}),
        )?;
        tx.update("Customer", id, &json!({"ssn": "second-ssn"}))?;
        let mut events = tx.take_changes()?;
        tx.log_changes(&mut events)?;
        published = events;
        Ok(())
    })
    .unwrap();
    published
}

/// The published events and the events read back from the log carry the
/// plaintext; the log rows hold only ciphertext.
fn assert_sealed_log(
    published: &[pylon_sync::ChangeEvent],
    raw_rows: &[String],
    read_back: &[pylon_sync::ChangeEvent],
) {
    assert_eq!(published.len(), 2);
    assert!(published.iter().all(|e| e.seq > 0));
    assert_eq!(published[0].data.as_ref().unwrap()["ssn"], "first-ssn");
    assert_eq!(published[1].data.as_ref().unwrap()["ssn"], "second-ssn");
    assert_eq!(published[1].prev_data.as_ref().unwrap()["ssn"], "first-ssn");
    assert_eq!(raw_rows.len(), 2);
    for raw in raw_rows {
        assert!(
            !raw.contains("first-ssn") && !raw.contains("second-ssn"),
            "plaintext in the change log: {raw}"
        );
        assert!(raw.contains("enc:v2:"), "{raw}");
    }
    assert_eq!(
        read_back.iter().map(|e| e.seq).collect::<Vec<_>>(),
        published.iter().map(|e| e.seq).collect::<Vec<_>>()
    );
    assert_eq!(read_back[1].data.as_ref().unwrap()["ssn"], "second-ssn");
    assert_eq!(read_back[1].prev_data.as_ref().unwrap()["ssn"], "first-ssn");
}

#[test]
fn the_sqlite_change_log_holds_encrypted_fields_as_ciphertext() {
    with_encryption_key(|| {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::open(
            dir.path().join("log.sqlite").to_str().unwrap(),
            manifest_with_encrypted_ssn(),
        )
        .unwrap();
        let id = "abababababababababababababababababababab";
        let published = log_insert_and_update(&rt, id);
        let first = published[0].seq;
        let raw: Vec<String> = {
            let conn = rt.lock_conn_pub().unwrap();
            let mut stmt = conn
                .prepare(
                    "SELECT CAST(data AS TEXT) || ' ' || COALESCE(CAST(prev_data AS TEXT), '') \
                     FROM _pylon_change_log WHERE seq >= ?1 ORDER BY seq",
                )
                .unwrap();
            stmt.query_map([first as i64], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let read_back = rt.sqlite_change_log_pull_range(first - 1, 10).unwrap();
        assert_sealed_log(&published, &raw, &read_back);
        let recent = rt.sqlite_change_log_load_recent(2, usize::MAX);
        assert_eq!(recent[1].data.as_ref().unwrap()["ssn"], "second-ssn");
    });
}

#[test]
fn the_postgres_change_log_holds_encrypted_fields_as_ciphertext() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    with_encryption_key(|| {
        let manifest = manifest_with_encrypted_ssn();
        let mut adapter =
            pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
        adapter
            .exec_raw("DROP TABLE IF EXISTS \"Customer\" CASCADE")
            .unwrap();
        let plan = adapter.plan_from_live(&manifest).unwrap();
        adapter.apply_plan(&plan).unwrap();
        let rt = Runtime::open_postgres(&url, manifest).unwrap();
        let id = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        let published = log_insert_and_update(&rt, id);
        let first = published[0].seq;
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        let raw: Vec<String> = client
            .query(
                "SELECT data::text || ' ' || COALESCE(prev_data::text, '') \
                 FROM pylon_change_log WHERE seq >= $1 ORDER BY seq",
                &[&(first as i64)],
            )
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let read_back = rt.pg_change_log_pull_range(first - 1, 10).unwrap();
        assert_sealed_log(&published, &raw, &read_back);
    });
}

/// Rotation re-encrypts the sealed values in the change log, so the log
/// still opens after the old key is removed.
fn assert_log_rotates(
    open: impl Fn(&str, &str) -> Runtime,
    read: impl Fn(&Runtime, u64) -> Vec<pylon_sync::ChangeEvent>,
    id: &str,
) {
    let first = {
        let rt = open(OLD_KEY, "");
        log_insert_and_update(&rt, id)[0].seq
    };
    {
        let rt = open(NEW_KEY, OLD_KEY);
        let report = rt.rotate_encrypted_fields(1).unwrap();
        assert!(report.log_events_scanned >= 2, "{report:?}");
        assert_eq!(report.failed, 0, "{report:?}");
        // The table value, and the insert's data, the update's data and
        // the update's prev_data in the log.
        assert!(report.rotated >= 4, "{report:?}");
        let again = rt.rotate_encrypted_fields(1).unwrap();
        assert_eq!(again.rotated, 0, "{again:?}");
    }
    let rt = open(NEW_KEY, "");
    let events = read(&rt, first - 1);
    assert_eq!(events[0].data.as_ref().unwrap()["ssn"], "first-ssn");
    assert_eq!(events[1].data.as_ref().unwrap()["ssn"], "second-ssn");
    assert_eq!(events[1].prev_data.as_ref().unwrap()["ssn"], "first-ssn");
}

#[test]
fn rotation_re_encrypts_the_sqlite_change_log() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rotate-log.db");
    let path = path.to_str().unwrap().to_string();
    assert_log_rotates(
        |current, previous| open_with_keys(&path, current, previous),
        |rt, since| rt.sqlite_change_log_pull_range(since, 10).unwrap(),
        "efefefefefefefefefefefefefefefefefefefef",
    );
}

#[test]
fn rotation_re_encrypts_the_postgres_change_log() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Customer\" CASCADE")
        .unwrap();
    let plan = adapter
        .plan_from_live(&manifest_with_encrypted_ssn())
        .unwrap();
    adapter.apply_plan(&plan).unwrap();
    let open = |current: &str, previous: &str| {
        std::env::set_var("PYLON_ENCRYPTION_KEY", current);
        if previous.is_empty() {
            std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
        } else {
            std::env::set_var("PYLON_ENCRYPTION_PREVIOUS_KEYS", previous);
        }
        let rt = Runtime::open_postgres(&url, manifest_with_encrypted_ssn()).unwrap();
        std::env::remove_var("PYLON_ENCRYPTION_KEY");
        std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
        rt
    };
    // Rows other tests logged under other keys would fail to rotate.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client
        .execute(
            "DELETE FROM pylon_change_log WHERE entity = 'Customer'",
            &[],
        )
        .ok();
    assert_log_rotates(
        open,
        |rt, since| rt.pg_change_log_pull_range(since, 10).unwrap(),
        "fafafafafafafafafafafafafafafafafafafafa",
    );
}

/// An event whose encrypted fields are all null needs no key to log.
#[test]
fn an_event_without_encrypted_values_logs_without_a_key() {
    use pylon_http::DataStore;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    std::env::remove_var("PYLON_ENCRYPTION_KEY");
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::open(
        dir.path().join("nokey.db").to_str().unwrap(),
        manifest_with_encrypted_ssn(),
    )
    .unwrap();
    let mut events = vec![pylon_sync::ChangeEvent {
        seq: 0,
        entity: "Customer".into(),
        row_id: "c1".into(),
        kind: pylon_sync::ChangeKind::Delete,
        data: None,
        prev_data: Some(json!({"id": "c1", "name": "n", "ssn": null})),
        timestamp: "2026-12-12T00:00:00Z".into(),
    }];
    rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
        .unwrap();
    assert!(events[0].seq > 0);
}

/// A logged event whose values no configured key opens is not served:
/// read rules would run on ciphertext. The read reports the log as
/// unreadable, which the sync engine retries.
#[test]
fn a_logged_event_that_does_not_decrypt_is_not_served() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("no-old-key.db");
    let path = path.to_str().unwrap();
    let first = {
        let rt = open_with_keys(path, OLD_KEY, "");
        log_insert_and_update(&rt, "abababababababababababababababababababab")[0].seq
    };
    let rt = std::sync::Arc::new(open_with_keys(path, NEW_KEY, ""));
    assert_unreadable_events_fail_the_pull(rt, first, false);
}

#[test]
fn a_postgres_logged_event_that_does_not_decrypt_is_not_served() {
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        return;
    };
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut adapter = pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
    adapter
        .exec_raw("DROP TABLE IF EXISTS \"Customer\" CASCADE")
        .unwrap();
    let plan = adapter
        .plan_from_live(&manifest_with_encrypted_ssn())
        .unwrap();
    adapter.apply_plan(&plan).unwrap();
    let open = |key: &str| {
        std::env::set_var("PYLON_ENCRYPTION_KEY", key);
        let rt = Runtime::open_postgres(&url, manifest_with_encrypted_ssn()).unwrap();
        std::env::remove_var("PYLON_ENCRYPTION_KEY");
        rt
    };
    let first =
        log_insert_and_update(&open(OLD_KEY), "acacacacacacacacacacacacacacacacacacacac")[0].seq;
    let rt = std::sync::Arc::new(open(NEW_KEY));
    assert_unreadable_events_fail_the_pull(std::sync::Arc::clone(&rt), first, true);
    // Other tests read this table under other keys.
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client
        .execute(
            "DELETE FROM pylon_change_log WHERE seq >= $1",
            &[&(first as i64)],
        )
        .unwrap();
}

/// After a restart with a key that cannot open events logged after
/// `first - 1`, the range reader reports them unreadable, and a pull from
/// before them fails with that error (the endpoint answers 503) instead
/// of telling the client it is current.
fn assert_unreadable_events_fail_the_pull(rt: std::sync::Arc<Runtime>, first: u64, postgres: bool) {
    use pylon_sync::{ChangeLog, ChangeLogStore, PullError, StoreReadError, SyncCursor};
    let read = if postgres {
        rt.pg_change_log_pull_range(first - 1, 10)
    } else {
        rt.sqlite_change_log_pull_range(first - 1, 10)
    };
    assert!(matches!(read, Err(StoreReadError::Unreadable)), "{read:?}");
    let head = rt.bootstrap_change_log().unwrap();
    let store: std::sync::Arc<dyn ChangeLogStore> = if postgres {
        std::sync::Arc::new(pylon_runtime::change_log_store::PgChangeLogStore::new(
            std::sync::Arc::clone(&rt),
        ))
    } else {
        std::sync::Arc::new(pylon_runtime::change_log_store::SqliteChangeLogStore::new(
            std::sync::Arc::clone(&rt),
        ))
    };
    let log = ChangeLog::new()
        .with_initial_seq(head.seq)
        .with_gap_floor(head.gap_floor)
        .with_store(store);
    let pulled = log.pull(
        &SyncCursor {
            last_seq: first - 1,
        },
        100,
    );
    assert!(
        matches!(pulled, Err(PullError::Store(StoreReadError::Unreadable))),
        "{pulled:?}"
    );
}
