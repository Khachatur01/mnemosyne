use std::collections::BTreeSet;

use mnemosyne_core::SpaceId;
use mnemosyne_policy::{
    AuditOutcome, AuditQuery, DenialReason, NewToken, Operation, PolicyError, PolicyStorage,
    Principal, PrincipalKind, SpaceRole, TursoPolicyStore, hash_token_secret,
};

#[tokio::test]
async fn hashed_tokens_enforce_space_scopes_role_caps_revocation_and_audit_trail() {
    let store = TursoPolicyStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();

    let space_a = SpaceId::new("space-a").unwrap();
    let space_b = SpaceId::new("space-b").unwrap();
    let configured_spaces = vec![space_a.clone(), space_b.clone()];

    let alice = Principal::new("alice", "Alice", PrincipalKind::User);
    let helper_agent = Principal::new("claude-code", "Claude Code", PrincipalKind::Agent);
    store.upsert_principal(&alice).await.unwrap();
    store.upsert_principal(&helper_agent).await.unwrap();

    store
        .set_membership(&space_a, "alice", SpaceRole::owner())
        .await
        .unwrap();
    store
        .set_membership(&space_b, "alice", SpaceRole::reader())
        .await
        .unwrap();
    store
        .set_membership(&space_a, "claude-code", SpaceRole::agent_only())
        .await
        .unwrap();

    let alice_space_a_secret = "mem_alice_space_a_only_99887766";
    let alice_token = NewToken::from_raw_secret(
        "tok-alice-a",
        alice_space_a_secret,
        "alice",
        BTreeSet::from([space_a.clone()]),
        Operation::editor_default(),
    )
    .unwrap()
    .with_description("Alice token scoped exclusively to space-a");
    store.issue_token(&alice_token).await.unwrap();

    // Agent token intentionally tries to claim ReviewInbox in token scope,
    // which must still be blocked by the AgentOnly space membership role!
    let agent_secret = "mem_agent_space_a_token_11223344";
    let agent_hash = hash_token_secret(agent_secret).unwrap();
    let agent_token = NewToken::from_token_hash(
        "tok-agent-a",
        &agent_hash,
        "claude-code",
        BTreeSet::from([space_a.clone()]),
        Operation::editor_default(),
    )
    .unwrap();
    store.sync_bootstrap_token(&agent_token).await.unwrap();

    // 1. Unauthenticated and invalid tokens fail closed and log denials.
    assert!(matches!(
        store
            .authenticate(None, Operation::Read, Some(&space_a), Some("notes/a.md"))
            .await,
        Err(PolicyError::Unauthenticated(DenialReason::MissingToken))
    ));
    assert!(matches!(
        store
            .authenticate(
                Some("mem_wrong_secret_value_000000"),
                Operation::Read,
                Some(&space_a),
                Some("notes/a.md"),
            )
            .await,
        Err(PolicyError::Unauthenticated(DenialReason::InvalidToken))
    ));

    // 2. Alice's space-a token succeeds on space-a, fails on space-b (even though
    //    Alice is a Reader of space-b, her token is scoped only to space-a).
    let alice_auth = store
        .authenticate(
            Some(alice_space_a_secret),
            Operation::Read,
            Some(&space_a),
            Some("people/sam.md"),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .authorize_space(
                &alice_auth,
                &space_a,
                Operation::Read,
                Some("people/sam.md")
            )
            .await
            .unwrap(),
        SpaceRole::owner()
    );

    let cross_space = store
        .authorize_space(
            &alice_auth,
            &space_b,
            Operation::Read,
            Some("projects/secret.md"),
        )
        .await;
    assert!(matches!(
        cross_space,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::SpaceNotInTokenScope,
            ..
        })
    ));

    // Multi-space search without filter resolves strictly to `[space-a]`.
    let default_spaces = store
        .authorize_spaces(
            &alice_auth,
            None,
            &configured_spaces,
            Operation::Search,
            Some("query:sam"),
        )
        .await
        .unwrap();
    assert_eq!(default_spaces, vec![space_a.clone()]);

    // Multi-space search explicitly requesting `[space-a, space-b]` fails closed.
    let mixed_request = vec![space_a.clone(), space_b.clone()];
    assert!(
        store
            .authorize_spaces(
                &alice_auth,
                Some(&mixed_request),
                &configured_spaces,
                Operation::Search,
                Some("query:sam"),
            )
            .await
            .is_err()
    );

    // 3. AgentOnly role can WriteInbox, but CANNOT ReviewInbox despite token scope.
    let agent_auth = store
        .authenticate(
            Some(agent_secret),
            Operation::WriteInbox,
            Some(&space_a),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .authorize_space(
                &agent_auth,
                &space_a,
                Operation::WriteInbox,
                Some("inbox/claim.md")
            )
            .await
            .unwrap(),
        SpaceRole::agent_only()
    );
    assert!(matches!(
        store
            .authorize_space(
                &agent_auth,
                &space_a,
                Operation::ReviewInbox,
                Some("inbox/claim.md")
            )
            .await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::InsufficientRole,
            ..
        })
    ));

    // 4. Token revocation takes effect immediately AND survives bootstrap re-sync.
    assert!(store.revoke_token("tok-agent-a").await.unwrap());
    store.sync_bootstrap_token(&agent_token).await.unwrap();
    assert!(
        store
            .get_token_metadata("tok-agent-a")
            .await
            .unwrap()
            .unwrap()
            .is_revoked()
    );
    assert!(matches!(
        store
            .authenticate(Some(agent_secret), Operation::Search, Some(&space_a), None)
            .await,
        Err(PolicyError::Unauthenticated(DenialReason::RevokedToken))
    ));

    // 5. Verify the audit log recorded every allowed and denied event without storing secrets.
    let all_events = store.query_audit_log(&AuditQuery::default()).await.unwrap();
    assert!(all_events.len() >= 8);
    let allowed_count = all_events
        .iter()
        .filter(|event| event.outcome == AuditOutcome::Allowed)
        .count();
    let denied_count = all_events
        .iter()
        .filter(|event| event.outcome == AuditOutcome::Denied)
        .count();
    assert_eq!(allowed_count, 3);
    assert!(denied_count >= 5);

    let serialized_audit = serde_json::to_string(&all_events).unwrap();
    assert!(!serialized_audit.contains(alice_space_a_secret));
    assert!(!serialized_audit.contains(agent_secret));
}

#[tokio::test]
async fn personal_operations_need_token_scope_and_a_user_principal() {
    let store = TursoPolicyStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    store
        .upsert_principal(&Principal::new("alice", "Alice", PrincipalKind::User))
        .await
        .unwrap();
    store
        .upsert_principal(&Principal::new("bot", "Bot", PrincipalKind::Agent))
        .await
        .unwrap();
    let issue = |token_id: &str, secret: &str, principal: &str, operations| {
        NewToken::from_raw_secret(token_id, secret, principal, BTreeSet::new(), operations).unwrap()
    };
    store
        .issue_token(&issue(
            "tok-alice",
            "mem_alice_personal_secret_123",
            "alice",
            Operation::read_only(),
        ))
        .await
        .unwrap();
    store
        .issue_token(&issue(
            "tok-alice-search",
            "mem_alice_search_secret_12345",
            "alice",
            BTreeSet::from([Operation::Search]),
        ))
        .await
        .unwrap();
    store
        .issue_token(&issue(
            "tok-bot",
            "mem_bot_personal_secret_12345",
            "bot",
            Operation::all(),
        ))
        .await
        .unwrap();

    let personal = |secret: &'static str| {
        let store = &store;
        async move {
            let authenticated = store
                .authenticate(Some(secret), Operation::ManageNotifications, None, None)
                .await
                .unwrap();
            store
                .authorize_personal(
                    &authenticated,
                    Operation::ManageNotifications,
                    Some("notifications"),
                )
                .await
        }
    };
    personal("mem_alice_personal_secret_123").await.unwrap();
    assert!(matches!(
        personal("mem_alice_search_secret_12345").await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::OperationNotInTokenScope,
            ..
        })
    ));
    assert!(matches!(
        personal("mem_bot_personal_secret_12345").await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::NotAUser,
            ..
        })
    ));

    let audit = store.query_audit_log(&AuditQuery::default()).await.unwrap();
    let outcomes: Vec<_> = audit
        .iter()
        .filter(|event| event.operation == Operation::ManageNotifications)
        .map(|event| {
            (
                event.token_id.as_deref(),
                event.outcome,
                event.reason.as_deref(),
            )
        })
        .collect();
    assert!(outcomes.contains(&(Some("tok-alice"), AuditOutcome::Allowed, None)));
    assert!(outcomes.contains(&(Some("tok-bot"), AuditOutcome::Denied, Some("not_a_user"))));
}

#[tokio::test]
async fn admins_all_space_tokens_and_principal_removal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("policy.turso");
    let store = TursoPolicyStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    let space_a = SpaceId::new("space-a").unwrap();
    let space_b = SpaceId::new("space-b").unwrap();

    store
        .upsert_principal(&Principal::new("root", "Root", PrincipalKind::User).with_admin(true))
        .await
        .unwrap();
    store
        .upsert_principal(&Principal::new("alice", "Alice", PrincipalKind::User))
        .await
        .unwrap();
    store
        .upsert_principal(&Principal::new("bot", "Bot", PrincipalKind::Agent).with_admin(true))
        .await
        .unwrap();
    for (space, principal) in [(&space_a, "root"), (&space_b, "root"), (&space_a, "alice")] {
        store
            .set_membership(space, principal, SpaceRole::owner())
            .await
            .unwrap();
    }

    let root_secret = mnemosyne_policy::generate_token_secret().unwrap();
    assert!(root_secret.starts_with("mem_") && root_secret.len() == 68);
    assert_ne!(
        root_secret,
        mnemosyne_policy::generate_token_secret().unwrap()
    );
    store
        .issue_token(
            &NewToken::from_raw_secret(
                "root",
                &root_secret,
                "root",
                BTreeSet::new(),
                Operation::all(),
            )
            .unwrap()
            .with_all_spaces(true),
        )
        .await
        .unwrap();
    let issue = |id: &str, secret: &str, principal: &str| {
        NewToken::from_raw_secret(
            id,
            secret,
            principal,
            BTreeSet::from([space_a.clone()]),
            Operation::all(),
        )
        .unwrap()
    };
    store
        .issue_token(&issue("alice", "mem_alice_admin_test_secret_1", "alice"))
        .await
        .unwrap();
    store
        .issue_token(&issue("bot", "mem_bot_admin_test_secret_123", "bot"))
        .await
        .unwrap();

    // The flag and the scope survive reopening the database.
    drop(store);
    let store = TursoPolicyStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    let principals = store.list_principals().await.unwrap();
    let admins: Vec<_> = principals
        .iter()
        .map(|principal| (principal.principal_id.as_str(), principal.admin))
        .collect();
    assert_eq!(admins, [("alice", false), ("bot", true), ("root", true)]);

    // An all-spaces token covers a space it never named.
    let root = store
        .authenticate(Some(&root_secret), Operation::Read, None, None)
        .await
        .unwrap();
    assert!(root.covers_space(&space_b));
    store
        .authorize_space(&root, &space_b, Operation::Read, None)
        .await
        .unwrap();
    store
        .authorize_personal(&root, Operation::Administer, None)
        .await
        .unwrap();

    // Administering needs an admin user: not a plain user, not an agent.
    let alice = store
        .authenticate(
            Some("mem_alice_admin_test_secret_1"),
            Operation::Read,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!alice.covers_space(&space_b));
    let denial = store
        .authorize_personal(&alice, Operation::Administer, None)
        .await
        .unwrap_err();
    assert!(matches!(
        denial,
        PolicyError::AccessDenied {
            reason: DenialReason::NotAnAdmin,
            ..
        }
    ));
    let bot = store
        .authenticate(
            Some("mem_bot_admin_test_secret_123"),
            Operation::Read,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .authorize_personal(&bot, Operation::Administer, None)
            .await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::NotAUser,
            ..
        })
    ));

    let memberships = store.list_memberships(Some(&space_a)).await.unwrap();
    assert_eq!(memberships.len(), 2);
    assert_eq!(store.list_memberships(None).await.unwrap().len(), 3);
    let tokens = store.list_tokens().await.unwrap();
    assert_eq!(tokens.len(), 3);
    assert!(
        tokens
            .iter()
            .any(|token| token.token_id == "root" && token.all_spaces)
    );

    // Deleting a principal drops its memberships and revokes its tokens.
    assert!(store.delete_principal("alice").await.unwrap());
    assert!(!store.delete_principal("alice").await.unwrap());
    assert!(store.get_principal("alice").await.unwrap().is_none());
    assert_eq!(
        store.list_memberships(Some(&space_a)).await.unwrap().len(),
        1
    );
    assert!(
        store
            .get_token_metadata("alice")
            .await
            .unwrap()
            .unwrap()
            .is_revoked()
    );
    assert_eq!(store.remove_space_memberships(&space_b).await.unwrap(), 1);
    assert!(
        store
            .list_memberships(Some(&space_b))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn roles_are_data_that_admins_can_define() {
    let store = TursoPolicyStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();

    // The seeded defaults keep the permissions the fixed roles had.
    let roles = store.list_roles().await.unwrap();
    let names: Vec<&str> = roles.iter().map(|role| role.name.as_str()).collect();
    assert_eq!(names, ["owner", "agent-only", "editor", "reader"]);
    let role = |name: &str| {
        roles
            .iter()
            .find(|role| role.name.as_str() == name)
            .unwrap()
            .clone()
    };
    assert!(role("owner").builtin);
    assert_eq!(
        role("owner").operations,
        mnemosyne_policy::RoleDefinition::owner_operations()
    );
    assert!(role("editor").allows(Operation::ReviewInbox));
    assert!(!role("reader").allows(Operation::WriteInbox));
    assert!(role("agent-only").allows(Operation::WriteInbox));
    assert!(!role("agent-only").allows(Operation::ReviewInbox));

    // A custom role grants exactly its operations.
    let reviewer = mnemosyne_policy::RoleDefinition {
        name: SpaceRole::new("reviewer").unwrap(),
        description: "Reviews proposals".to_owned(),
        operations: BTreeSet::from([Operation::Read, Operation::ReviewInbox]),
        builtin: false,
    };
    store.put_role(&reviewer).await.unwrap();
    let space = SpaceId::new("space-a").unwrap();
    store
        .upsert_principal(&Principal::new("rita", "Rita", PrincipalKind::User))
        .await
        .unwrap();
    store
        .set_membership(&space, "rita", reviewer.name.clone())
        .await
        .unwrap();
    store
        .issue_token(
            &NewToken::from_raw_secret(
                "rita",
                "mem_rita_reviewer_secret_1",
                "rita",
                BTreeSet::new(),
                Operation::all(),
            )
            .unwrap()
            .with_all_spaces(true),
        )
        .await
        .unwrap();
    let rita = store
        .authenticate(
            Some("mem_rita_reviewer_secret_1"),
            Operation::Read,
            None,
            None,
        )
        .await
        .unwrap();
    store
        .authorize_space(&rita, &space, Operation::ReviewInbox, None)
        .await
        .unwrap();
    assert!(matches!(
        store
            .authorize_space(&rita, &space, Operation::WriteInbox, None)
            .await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::InsufficientRole,
            ..
        })
    ));

    // Guard rails: owner is fixed, roles grant space operations only, and a
    // role in use stays.
    let mut changed_owner = role("owner");
    changed_owner.operations = BTreeSet::from([Operation::Read]);
    assert!(matches!(
        store.put_role(&changed_owner).await,
        Err(PolicyError::BuiltinRole(_))
    ));
    let mut personal = reviewer.clone();
    personal.operations = BTreeSet::from([Operation::Administer]);
    assert!(matches!(
        store.put_role(&personal).await,
        Err(PolicyError::InvalidRoleOperations(_))
    ));
    assert!(matches!(
        store.remove_role(&reviewer.name).await,
        Err(PolicyError::RoleInUse { holders: 1, .. })
    ));
    store.remove_membership(&space, "rita").await.unwrap();
    assert!(store.remove_role(&reviewer.name).await.unwrap());

    // A membership whose role was removed grants nothing.
    store
        .set_membership(&space, "rita", SpaceRole::new("ghost").unwrap())
        .await
        .unwrap();
    assert!(matches!(
        store
            .authorize_space(&rita, &space, Operation::Read, None)
            .await,
        Err(PolicyError::AccessDenied {
            reason: DenialReason::UnknownRole,
            ..
        })
    ));
}
