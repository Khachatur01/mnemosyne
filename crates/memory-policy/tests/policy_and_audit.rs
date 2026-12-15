use std::collections::BTreeSet;

use memory_core::SpaceId;
use memory_policy::{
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
        .set_membership(&space_a, "alice", SpaceRole::Owner)
        .await
        .unwrap();
    store
        .set_membership(&space_b, "alice", SpaceRole::Reader)
        .await
        .unwrap();
    store
        .set_membership(&space_a, "claude-code", SpaceRole::AgentOnly)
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
        SpaceRole::Owner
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
        SpaceRole::AgentOnly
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
