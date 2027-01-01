//! Security keys: only an attested hardware key registers, every signature
//! needs a touch and the PIN on the page's own host, and nothing signed once
//! passes twice.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use ciborium::Value as Cbor;
use common::security_key::{BE, FakeKey, Registration, UP, UV, b64, unb64};
use common::{Harness, ORIGIN};
use serde_json::{Value, json};
use yarvis_server::config::Config;
use yarvis_server::security_keys::webauthn::{
    AttestationRoots, Expected, NewCredential, Refused, verify_assertion, verify_registration,
};
use yarvis_server::security_keys::{Page, begin_signing, finish_signing};

const RP: &str = "localhost";
const CHALLENGE: &[u8] = &[9; 32];

fn expected() -> Expected<'static> {
    Expected {
        rp_id: RP,
        origin: ORIGIN,
        challenge: CHALLENGE,
    }
}

fn verify(registration: &Registration, roots: &AttestationRoots) -> Result<NewCredential, Refused> {
    verify_registration(
        &registration.client_data_json,
        &registration.attestation_object,
        expected(),
        roots,
    )
}

/// Registers `key` against `roots`, returning the vendor it chained to.
fn register(key: &FakeKey, roots: &AttestationRoots) -> Result<&'static str, Refused> {
    verify(&key.register(RP, ORIGIN, CHALLENGE), roots).map(|c| c.vendor)
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: Result<T, Refused>, why: &str) {
    let refused = result.unwrap_err();
    assert!(refused.0.contains(why), "expected {why:?}, got {refused}");
}

#[test]
fn an_attested_key_registers_and_names_its_root() {
    let key = FakeKey::new(1);
    let credential = verify(&key.register(RP, ORIGIN, CHALLENGE), &key.roots()).unwrap();
    assert_eq!(credential.vendor, "Test Key");
    assert_eq!(credential.credential_id, key.credential_id);
    assert_eq!(credential.public_key, key.public_key());
    assert_eq!(credential.aaguid, key.aaguid);
    assert_eq!(credential.sign_count, 0);
}

#[test]
fn a_key_whose_attestation_chains_elsewhere_is_refused() {
    let key = FakeKey::new(1);
    let other = FakeKey::new(2);
    assert_refused(register(&key, &other.roots()), "YubiKey or Titan CA");
    // The real pinned CAs don't trust a software key either.
    assert_refused(
        register(&key, &AttestationRoots::pinned()),
        "YubiKey or Titan CA",
    );
}

#[test]
fn a_key_under_an_intermediate_registers_whether_or_not_it_sends_it() {
    let mut key = FakeKey::under_intermediate(1);
    assert_eq!(register(&key, &key.roots()), Ok("Test Key"));

    key.sends_intermediate = false;
    assert_refused(register(&key, &key.roots()), "YubiKey or Titan CA");
    // The pinned intermediates fill in what the key left out.
    let with_pool =
        AttestationRoots::from_der(&[("Test Key", key.root_der())], &[key.intermediate_der()]);
    assert_eq!(register(&key, &with_pool), Ok("Test Key"));
}

/// Yubico's newer keys chain through a root its other applets may share, so
/// the FIDO CA below it is the anchor. A CA beside it under the same root
/// must not reach the anchor.
#[test]
fn a_ca_below_a_shared_root_is_the_anchor_and_its_siblings_are_refused() {
    let key = FakeKey::under_intermediate(1);
    let fido_ca_only = AttestationRoots::from_der(&[("Test Key", key.intermediate_der())], &[]);
    assert_eq!(register(&key, &fido_ca_only), Ok("Test Key"));

    let sibling_only = AttestationRoots::from_der(&[("Test Key", key.sibling_ca_der())], &[]);
    assert_refused(register(&key, &sibling_only), "YubiKey or Titan CA");
}

#[test]
fn the_vendor_is_the_one_whose_ca_the_chain_reaches() {
    let yubikey = FakeKey::new(1);
    let titan = FakeKey::new(2);
    let both = AttestationRoots::from_der(
        &[("YubiKey", yubikey.root_der()), ("Titan", titan.root_der())],
        &[],
    );
    assert_eq!(register(&yubikey, &both), Ok("YubiKey"));
    assert_eq!(register(&titan, &both), Ok("Titan"));
}

#[test]
fn a_key_without_attestation_is_refused() {
    let mut key = FakeKey::new(1);
    key.fmt = "none";
    assert_refused(register(&key, &key.roots()), "make and model");
}

#[test]
fn the_attestation_signature_must_verify() {
    let key = FakeKey::new(1);
    let registration = key.register_with(RP, ORIGIN, CHALLENGE, |object| {
        let Cbor::Map(statement) = &mut object[1].1 else {
            panic!("attStmt is a map")
        };
        let Cbor::Bytes(sig) = &mut statement[1].1 else {
            panic!("sig is bytes")
        };
        let last = sig.len() - 1;
        sig[last] ^= 1;
    });
    assert_refused(
        verify(&registration, &key.roots()),
        "attestation signature doesn't verify",
    );
}

#[test]
fn a_malformed_attestation_object_is_refused() {
    let key = FakeKey::new(1);
    let roots = key.roots();
    let with = |edit: fn(&mut Vec<(Cbor, Cbor)>)| {
        verify(&key.register_with(RP, ORIGIN, CHALLENGE, edit), &roots)
    };

    assert_refused(
        with(|object| object.push((Cbor::Text("fmt".into()), Cbor::Text("packed".into())))),
        "attestation object",
    );
    assert_refused(
        with(|object| object.push((Cbor::Text("extra".into()), Cbor::Null))),
        "attestation object",
    );
    assert_refused(
        with(|object| {
            let Cbor::Map(statement) = &mut object[1].1 else {
                panic!("attStmt is a map")
            };
            statement[2].1 = Cbor::Array(Vec::new());
        }),
        "attestation statement",
    );

    let mut trailing = key.register(RP, ORIGIN, CHALLENGE);
    trailing.attestation_object.push(0);
    assert_refused(verify(&trailing, &roots), "attestation object");

    let mut padded = FakeKey::new(1);
    padded.auth_data_suffix = vec![0];
    assert_refused(register(&padded, &padded.roots()), "left over");
}

#[test]
fn registration_needs_the_pin_and_a_credential_that_cant_sync() {
    let mut key = FakeKey::new(1);
    key.flags = UP;
    assert_refused(register(&key, &key.roots()), "PIN");
    key.flags = UV;
    assert_refused(register(&key, &key.roots()), "touched");
    key.flags = UP | UV | BE;
    assert_refused(register(&key, &key.roots()), "synced");
}

#[test]
fn registration_is_bound_to_the_page_and_the_challenge() {
    let key = FakeKey::new(1);
    let roots = key.roots();
    let check = |rp: &str, origin: &str, challenge: &[u8]| {
        verify(&key.register(rp, origin, challenge), &roots)
    };
    assert_refused(check(RP, "http://localhost:9999", CHALLENGE), "origin");
    assert_refused(check(RP, ORIGIN, &[8; 32]), "challenge");
    assert_refused(
        check("evil.example.com", ORIGIN, CHALLENGE),
        "different site",
    );

    let mut framed = FakeKey::new(1);
    framed.cross_origin = true;
    assert_refused(register(&framed, &framed.roots()), "embedded");
}

#[test]
fn a_signature_passes_once_and_only_as_signed() {
    let mut key = FakeKey::new(1);
    let public_key = key.public_key();
    let signature = key.sign(RP, ORIGIN, CHALLENGE);
    let assertion = signature.as_assertion();
    assert_eq!(
        verify_assertion(assertion, expected(), &public_key, 0),
        Ok(1)
    );
    // The same signature again: its counter no longer moves past the stored one.
    assert_refused(
        verify_assertion(assertion, expected(), &public_key, 1),
        "counter",
    );

    let mut tampered = signature.signature.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    let tampered = verify_assertion(
        yarvis_server::security_keys::webauthn::Assertion {
            signature: &tampered,
            ..assertion
        },
        expected(),
        &public_key,
        0,
    );
    assert!(
        matches!(&tampered, Err(Refused(why)) if why.starts_with("the signature")),
        "{tampered:?}"
    );

    let other = FakeKey::new(2).public_key();
    assert_refused(
        verify_assertion(assertion, expected(), &other, 0),
        "signature doesn't verify",
    );
}

#[test]
fn a_copied_key_is_refused_even_on_a_fresh_challenge() {
    let mut original = FakeKey::new(1);
    let mut copy = FakeKey::new(1);
    let public_key = original.public_key();
    let first = original.sign(RP, ORIGIN, CHALLENGE);
    let stored = verify_assertion(first.as_assertion(), expected(), &public_key, 0).unwrap();

    let fresh = Expected {
        challenge: &[7; 32],
        ..expected()
    };
    let copied = copy.sign(RP, ORIGIN, &[7; 32]);
    assert_refused(
        verify_assertion(copied.as_assertion(), fresh, &public_key, stored),
        "counter",
    );
    let next = original.sign(RP, ORIGIN, &[7; 32]);
    assert_eq!(
        verify_assertion(next.as_assertion(), fresh, &public_key, stored),
        Ok(2)
    );
}

#[test]
fn a_key_that_keeps_no_counter_passes_every_time_until_it_has_counted() {
    let mut key = FakeKey::new(1);
    key.counts = false;
    let public_key = key.public_key();
    for _ in 0..2 {
        let signature = key.sign(RP, ORIGIN, CHALLENGE);
        assert_eq!(
            verify_assertion(signature.as_assertion(), expected(), &public_key, 0),
            Ok(0)
        );
    }
    // Once a count is stored, a 0 is a step backwards.
    let signature = key.sign(RP, ORIGIN, CHALLENGE);
    assert_refused(
        verify_assertion(signature.as_assertion(), expected(), &public_key, 3),
        "counter",
    );
}

#[test]
fn a_signature_needs_the_pin_and_the_issued_challenge() {
    let mut key = FakeKey::new(1);
    let public_key = key.public_key();
    let wrong_challenge = key.sign(RP, ORIGIN, &[8; 32]);
    assert_refused(
        verify_assertion(wrong_challenge.as_assertion(), expected(), &public_key, 0),
        "challenge",
    );

    key.flags = UP;
    let no_pin = key.sign(RP, ORIGIN, CHALLENGE);
    assert_refused(
        verify_assertion(no_pin.as_assertion(), expected(), &public_key, 0),
        "PIN",
    );
}

async fn harness_trusting(key: &FakeKey) -> (Harness, String, String) {
    harness_on(Harness::new().await, key).await
}

async fn harness_on(mut h: Harness, key: &FakeKey) -> (Harness, String, String) {
    h.state.security_key_roots = Arc::new(key.roots());
    let laptop = h.setup().await;
    let laptop_id = h.device_id(&laptop).await;
    (h, laptop, laptop_id)
}

/// Starts a registration from [`ORIGIN`], returning the options' JSON.
async fn start_registration(h: &Harness, token: &str) -> Value {
    let (status, start) = h
        .call_from(
            Some(ORIGIN),
            "POST",
            "/api/security-keys/registration",
            Some(token),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{start}");
    start
}

/// Registers `key` through the routes from [`ORIGIN`]. Returns the stored row.
async fn register_over_http(h: &Harness, token: &str, key: &FakeKey) -> (StatusCode, Value) {
    let start = start_registration(h, token).await;
    let options = &start["publicKey"];
    assert_eq!(options["rp"]["id"], RP);
    assert_eq!(options["attestation"], "direct");
    assert_eq!(
        options["authenticatorSelection"]["userVerification"],
        "required"
    );
    let challenge = unb64(options["challenge"].as_str().unwrap());
    let r = key.register(RP, ORIGIN, &challenge);
    h.call_from(
        Some(ORIGIN),
        "POST",
        "/api/security-keys",
        Some(token),
        Some(json!({
            "challengeId": start["challengeId"],
            "name": "work YubiKey",
            "clientDataJson": b64(&r.client_data_json),
            "attestationObject": b64(&r.attestation_object),
        })),
    )
    .await
}

async fn list_keys(h: &Harness, token: &str) -> Vec<Value> {
    let (status, keys) = h.call("GET", "/api/security-keys", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "{keys}");
    keys.as_array().unwrap().clone()
}

fn local_page() -> Page {
    Page::from_origin(ORIGIN, &[]).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_registers_signs_and_is_revoked_over_the_routes() {
    let mut key = FakeKey::new(1);
    let (h, laptop, laptop_id) = harness_trusting(&key).await;

    let (status, row) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    assert_eq!(row["vendor"], "Test Key");
    assert_eq!(row["rpId"], RP);
    let key_id = row["id"].as_str().unwrap().to_string();
    let added = h.events("security_key.added").await;
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].data["keyId"], key_id);
    assert_eq!(added[0].data["vendor"], "Test Key");

    // A second registration tells the browser to skip the key it has.
    let start = start_registration(&h, &laptop).await;
    assert_eq!(
        start["publicKey"]["excludeCredentials"],
        json!([{ "type": "public-key", "id": b64(&key.credential_id) }])
    );
    let (status, again) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(list_keys(&h, &laptop).await.len(), 1);

    let export = || async {
        let (status, body) = h
            .call("GET", "/api/security-keys/export", Some(&laptop), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let point = key.public_key();
    assert_eq!(
        export().await,
        json!({ "version": 1, "keys": [{
            "name": "work YubiKey",
            "vendor": "Test Key",
            "credentialId": b64(&key.credential_id),
            "publicKey": {
                "kty": "EC",
                "crv": "P-256",
                "x": b64(&point[1..33]),
                "y": b64(&point[33..]),
            },
            "rpId": RP,
            "origin": ORIGIN,
        }] })
    );

    // A key stored without its origin is left out rather than failing the rest.
    let db = h.state.store.db().unwrap();
    sqlx::query("UPDATE security_keys SET origin = NULL")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(export().await["keys"], json!([]));
    sqlx::query("UPDATE security_keys SET origin = $1")
        .bind(ORIGIN)
        .execute(db)
        .await
        .unwrap();

    let page = local_page();
    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    assert_eq!(
        request.public_key["allowCredentials"],
        json!([{ "type": "public-key", "id": b64(&key.credential_id) }])
    );
    let body = key.sign(RP, ORIGIN, &[5; 32]).body();
    let signed = finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap();
    assert_eq!(signed.key_id, key_id);
    assert_eq!(signed.sign_count, 1);
    assert!(list_keys(&h, &laptop).await[0]["lastUsedAt"].is_i64());
    // The challenge was taken by the first answer.
    let again = finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap_err();
    assert!(again.error.contains("already used"), "{}", again.error);

    // Another host has no key, even though this one does.
    let elsewhere = Page::from_origin(
        "https://mini.example.ts.net",
        &["https://mini.example.ts.net".to_string()],
    )
    .unwrap();
    let refused = begin_signing(&h.state, &laptop_id, &elsewhere, [5; 32])
        .await
        .unwrap_err();
    assert!(
        refused
            .error
            .contains("no security key is registered on mini.example.ts.net"),
        "{}",
        refused.error
    );

    let path = format!("/api/security-keys/{key_id}");
    let (status, body) = h.call("DELETE", &path, Some(&laptop), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        h.events("security_key.revoked").await[0].data["keyId"],
        key_id
    );
    let (status, body) = h.call("DELETE", &path, Some(&laptop), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // Revoked keys stay listed, for the audit trail.
    assert!(list_keys(&h, &laptop).await[0]["revokedAt"].is_i64());
    assert_eq!(export().await["keys"], json!([]));

    let refused = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap_err();
    assert!(
        refused.error.contains("no security key"),
        "{}",
        refused.error
    );
    let (status, body) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("revoked"), "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_challenge_works_only_for_the_device_and_page_it_was_issued_to() {
    let mut key = FakeKey::new(1);
    let (h, laptop, laptop_id) = harness_trusting(&key).await;
    let phone = h.login("phone").await;
    let (status, _) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::OK);

    let phone_id = h.device_id(&phone).await;
    let page = local_page();
    let other_port = Page::from_origin("http://localhost:1420", &[]).unwrap();
    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    let body = key.sign(RP, ORIGIN, &[5; 32]).body();
    for (device, page) in [(&phone_id, &page), (&laptop_id, &other_port)] {
        let refused = finish_signing(&h.state, device, page, &request.challenge_id, &body)
            .await
            .unwrap_err();
        assert!(
            refused.error.contains("expired or was already used"),
            "{}",
            refused.error
        );
    }
    finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_challenge_or_one_issued_to_register_signs_nothing() {
    let mut key = FakeKey::new(1);
    let (h, laptop, laptop_id) = harness_trusting(&key).await;
    let (status, _) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::OK);
    let page = local_page();

    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    sqlx::query("UPDATE security_key_challenges SET expires_at = 0 WHERE id = $1")
        .bind(&request.challenge_id)
        .execute(h.state.store.db().unwrap())
        .await
        .unwrap();
    let body = key.sign(RP, ORIGIN, &[5; 32]).body();
    let refused = finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap_err();
    assert!(refused.error.contains("expired"), "{}", refused.error);

    let registration = start_registration(&h, &laptop).await;
    let challenge = unb64(registration["publicKey"]["challenge"].as_str().unwrap());
    let body = key.sign(RP, ORIGIN, &challenge).body();
    let refused = finish_signing(
        &h.state,
        &laptop_id,
        &page,
        registration["challengeId"].as_str().unwrap(),
        &body,
    )
    .await
    .unwrap_err();
    assert!(refused.error.contains("expired"), "{}", refused.error);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_revoked_during_a_ceremony_signs_nothing() {
    let mut key = FakeKey::new(1);
    let (h, laptop, laptop_id) = harness_trusting(&key).await;
    let (_, row) = register_over_http(&h, &laptop, &key).await;
    let page = local_page();
    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();

    let path = format!("/api/security-keys/{}", row["id"].as_str().unwrap());
    let (status, body) = h.call("DELETE", &path, Some(&laptop), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let body = key.sign(RP, ORIGIN, &[5; 32]).body();
    let refused = finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap_err();
    assert!(refused.error.contains("revoked"), "{}", refused.error);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_copies_of_a_key_answering_at_once_pass_once() {
    let mut original = FakeKey::new(1);
    let mut copy = FakeKey::new(1);
    let (h, laptop, laptop_id) = harness_trusting(&original).await;
    let (status, _) = register_over_http(&h, &laptop, &original).await;
    assert_eq!(status, StatusCode::OK);
    let page = local_page();
    let first = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    let second = begin_signing(&h.state, &laptop_id, &page, [6; 32])
        .await
        .unwrap();
    // Both copies report counter 1.
    let first_body = original.sign(RP, ORIGIN, &[5; 32]).body();
    let second_body = copy.sign(RP, ORIGIN, &[6; 32]).body();

    let (a, b) = tokio::join!(
        finish_signing(
            &h.state,
            &laptop_id,
            &page,
            &first.challenge_id,
            &first_body
        ),
        finish_signing(
            &h.state,
            &laptop_id,
            &page,
            &second.challenge_id,
            &second_body
        ),
    );
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "{a:?} {b:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registering_and_revoking_need_a_fresh_admin_on_one_of_the_servers_pages() {
    let key = FakeKey::new(1);
    let (h, laptop, _) = harness_trusting(&key).await;
    let (_, token) = h.mint(&laptop, "bot", json!(["read", "approve"])).await;

    for (method, path) in [
        ("POST", "/api/security-keys/registration"),
        ("POST", "/api/security-keys"),
        ("DELETE", "/api/security-keys/some-key"),
    ] {
        let body = (path == "/api/security-keys").then(|| {
            json!({ "challengeId": "x", "name": "k", "clientDataJson": "", "attestationObject": "" })
        });
        let (status, body) = h
            .call_from(Some(ORIGIN), method, path, Some(&token), body)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }

    let (status, body) = h
        .call(
            "POST",
            "/api/security-keys/registration",
            Some(&laptop),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("own pages"), "{body}");
    let (status, body) = h
        .call_from(
            Some("https://evil.example.com"),
            "POST",
            "/api/security-keys/registration",
            Some(&laptop),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("own pages"), "{body}");
}

#[tokio::test]
async fn the_export_keeps_a_key_only_while_its_address_is_listed() {
    let removed = "https://old.example.ts.net";
    for (listed, kept) in [(removed, 1), ("https://new.example.ts.net", 0)] {
        let key = FakeKey::new(1);
        let mut config = Config::default();
        config.auth.origins = vec![listed.to_string()];
        let (h, laptop, _) = harness_on(Harness::with_config(config).await, &key).await;
        let (status, body) = register_over_http(&h, &laptop, &key).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        sqlx::query("UPDATE security_keys SET origin = $1")
            .bind(removed)
            .execute(h.state.store.db().unwrap())
            .await
            .unwrap();
        let (status, body) = h
            .call("GET", "/api/security-keys/export", Some(&laptop), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["keys"].as_array().unwrap().len(), kept, "{listed}");
    }
}
