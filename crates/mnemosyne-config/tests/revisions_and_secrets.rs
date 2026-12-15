use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use mnemosyne_config::{ConfigChange, ConfigError, ConfigStore, MasterKey, SecretChange};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Settings {
    spaces: Vec<String>,
}

fn change<'a>(
    based_on: Option<i64>,
    document: &'a Settings,
    secrets: &'a BTreeMap<String, SecretChange>,
    summary: &'a str,
) -> ConfigChange<'a, Settings> {
    ConfigChange {
        based_on,
        document,
        secrets,
        actor: "admin",
        summary,
    }
}

#[tokio::test]
async fn revisions_are_append_only_and_checked_against_their_base() {
    let store = ConfigStore::open_in_memory(MasterKey::generate().unwrap())
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    assert!(store.latest::<Settings>().await.unwrap().is_none());

    let none = BTreeMap::new();
    let first = Settings {
        spaces: vec!["private".to_owned()],
    };
    let revision = store
        .commit(change(None, &first, &none, "initial"))
        .await
        .unwrap();
    assert_eq!(revision.revision, 1);

    // A second "first" revision is a conflict, not an overwrite.
    let error = store
        .commit(change(None, &first, &none, "again"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ConfigError::Conflict {
            based_on: None,
            latest: Some(1)
        }
    ));

    let second = Settings {
        spaces: vec!["private".to_owned(), "family".to_owned()],
    };
    store
        .commit(change(Some(1), &second, &none, "add family"))
        .await
        .unwrap();
    assert!(matches!(
        store.commit(change(Some(1), &first, &none, "stale")).await,
        Err(ConfigError::Conflict {
            latest: Some(2),
            ..
        })
    ));

    let latest = store.latest::<Settings>().await.unwrap().unwrap();
    assert_eq!(latest.document, second);
    assert_eq!(latest.revision.revision, 2);
    assert_eq!(latest.revision.created_by, "admin");
    let history: Vec<_> = store
        .history(10)
        .await
        .unwrap()
        .into_iter()
        .map(|revision| (revision.revision, revision.summary))
        .collect();
    assert_eq!(
        history,
        [(2, "add family".to_owned()), (1, "initial".to_owned())]
    );
}

#[tokio::test]
async fn secrets_are_sealed_with_the_master_key_file() {
    let directory = tempfile::tempdir().unwrap();
    let key_path = directory.path().join("state/master.key");
    let database_path = directory.path().join("state/config.turso");
    let key = MasterKey::load_or_create(&key_path).unwrap();
    let mode = std::fs::metadata(&key_path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let store = ConfigStore::open(&database_path, key).await.unwrap();
    store.migrate().await.unwrap();
    let document = Settings { spaces: Vec::new() };
    let secrets = BTreeMap::from([
        (
            "provider:anthropic:api_key".to_owned(),
            SecretChange::Set("sk-ant-very-secret".to_owned()),
        ),
        (
            "channel:phone:bearer_token".to_owned(),
            SecretChange::Set("hook-secret".to_owned()),
        ),
    ]);
    store
        .commit(change(None, &document, &secrets, "keys"))
        .await
        .unwrap();
    drop(store);

    // The plain text never reaches the database file.
    let raw = std::fs::read(&database_path).unwrap();
    let wal = std::fs::read(database_path.with_extension("turso-wal")).unwrap_or_default();
    for bytes in [&raw, &wal] {
        assert!(
            !bytes
                .windows(b"sk-ant-very-secret".len())
                .any(|window| window == b"sk-ant-very-secret")
        );
    }

    let reopened = ConfigStore::open(
        &database_path,
        MasterKey::load_or_create(&key_path).unwrap(),
    )
    .await
    .unwrap();
    reopened.migrate().await.unwrap();
    let stored = reopened.secrets().await.unwrap();
    assert_eq!(stored["provider:anthropic:api_key"], "sk-ant-very-secret");
    assert_eq!(stored.len(), 2);

    let removal = BTreeMap::from([(
        "channel:phone:bearer_token".to_owned(),
        SecretChange::Remove,
    )]);
    reopened
        .commit(change(Some(1), &document, &removal, "drop hook"))
        .await
        .unwrap();
    assert_eq!(reopened.secrets().await.unwrap().len(), 1);
    drop(reopened);

    // Another key cannot open them.
    let stranger = ConfigStore::open(&database_path, MasterKey::generate().unwrap())
        .await
        .unwrap();
    assert!(matches!(
        stranger.secrets().await,
        Err(ConfigError::Undecryptable(name)) if name == "provider:anthropic:api_key"
    ));

    std::fs::write(&key_path, b"short").unwrap();
    assert!(MasterKey::load_or_create(&key_path).is_err());
}
