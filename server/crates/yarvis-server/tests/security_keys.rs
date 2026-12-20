//! Security keys: only an attested hardware key registers, every signature
//! needs a touch and the PIN on the page's own host, and nothing signed once
//! passes twice.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::security_key::{BE, FakeKey, UP, UV, b64, unb64};
use common::{Harness, ORIGIN};
use serde_json::{Value, json};
use yarvis_server::security_keys::webauthn::{
    Assertion, AttestationRoots, Expected, Refused, verify_assertion, verify_registration,
};
use yarvis_server::security_keys::{AssertionBody, Page, begin_signing, finish_signing};

const RP: &str = "localhost";
const CHALLENGE: &[u8] = &[9; 32];

fn expected() -> Expected<'static> {
    Expected {
        rp_id: RP,
        origin: ORIGIN,
        challenge: CHALLENGE,
    }
}

fn register(key: &FakeKey, roots: &AttestationRoots) -> Result<String, Refused> {
    let r = key.register(RP, ORIGIN, CHALLENGE);
    verify_registration(
        &r.client_data_json,
        &r.attestation_object,
        expected(),
        roots,
    )
    .map(|c| c.vendor.to_string())
}

#[test]
fn an_attested_key_registers_and_names_its_root() {
    let key = FakeKey::new(1);
    let r = key.register(RP, ORIGIN, CHALLENGE);
    let credential = verify_registration(
        &r.client_data_json,
        &r.attestation_object,
        expected(),
        &key.roots(),
    )
    .unwrap();
    assert_eq!(credential.vendor, "Test Key");
    assert_eq!(credential.credential_id, key.credential_id);
    assert_eq!(credential.public_key, key.public_key());
    assert_eq!(credential.aaguid, key.aaguid);
}

#[test]
fn a_key_whose_attestation_chains_elsewhere_is_refused() {
    let key = FakeKey::new(1);
    let other = FakeKey::new(2);
    let refused = register(&key, &other.roots()).unwrap_err();
    assert!(refused.0.contains("YubiKey or Titan root"), "{refused}");
    // The real pinned roots don't trust a software key either.
    assert!(register(&key, &AttestationRoots::pinned()).is_err());
}

#[test]
fn a_key_without_attestation_is_refused() {
    let mut key = FakeKey::new(1);
    key.fmt = "none";
    let refused = register(&key, &key.roots()).unwrap_err();
    assert!(refused.0.contains("make and model"), "{refused}");
}

#[test]
fn registration_needs_the_pin_and_a_credential_that_cant_sync() {
    let mut key = FakeKey::new(1);
    key.flags = UP;
    assert!(register(&key, &key.roots()).unwrap_err().0.contains("PIN"));
    key.flags = UV;
    assert!(
        register(&key, &key.roots())
            .unwrap_err()
            .0
            .contains("touched")
    );
    key.flags = UP | UV | BE;
    assert!(
        register(&key, &key.roots())
            .unwrap_err()
            .0
            .contains("synced")
    );
}

#[test]
fn registration_is_bound_to_the_page_and_the_challenge() {
    let key = FakeKey::new(1);
    let roots = key.roots();
    let check = |rp: &str, origin: &str, challenge: &[u8]| {
        let r = key.register(rp, origin, challenge);
        verify_registration(
            &r.client_data_json,
            &r.attestation_object,
            expected(),
            &roots,
        )
        .unwrap_err()
    };
    assert!(
        check(RP, "http://localhost:9999", CHALLENGE)
            .0
            .contains("origin")
    );
    assert!(check(RP, ORIGIN, &[8; 32]).0.contains("challenge"));
    assert!(
        check("evil.example.com", ORIGIN, CHALLENGE)
            .0
            .contains("different site")
    );

    let mut framed = FakeKey::new(1);
    framed.cross_origin = true;
    assert!(
        register(&framed, &framed.roots())
            .unwrap_err()
            .0
            .contains("embedded")
    );
}

#[test]
fn a_signature_passes_once_and_only_as_signed() {
    let mut key = FakeKey::new(1);
    let public_key = key.public_key();
    let s = key.sign(RP, ORIGIN, CHALLENGE);
    let assertion = Assertion {
        authenticator_data: &s.authenticator_data,
        client_data_json: &s.client_data_json,
        signature: &s.signature,
    };
    assert_eq!(
        verify_assertion(assertion, expected(), &public_key, 0),
        Ok(1)
    );
    // The same signature again: its counter no longer moves past the stored one.
    let replayed = verify_assertion(assertion, expected(), &public_key, 1).unwrap_err();
    assert!(replayed.0.contains("counter"), "{replayed}");

    let mut tampered = s.signature.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    let refused = verify_assertion(
        Assertion {
            signature: &tampered,
            ..assertion
        },
        expected(),
        &public_key,
        0,
    )
    .unwrap_err();
    assert!(refused.0.contains("signature"), "{refused}");

    let other = FakeKey::new(2).public_key();
    assert!(verify_assertion(assertion, expected(), &other, 0).is_err());
}

#[test]
fn a_signature_needs_the_pin_and_the_issued_challenge() {
    let mut key = FakeKey::new(1);
    let public_key = key.public_key();
    let wrong_challenge = key.sign(RP, ORIGIN, &[8; 32]);
    let refused = verify_assertion(
        Assertion {
            authenticator_data: &wrong_challenge.authenticator_data,
            client_data_json: &wrong_challenge.client_data_json,
            signature: &wrong_challenge.signature,
        },
        expected(),
        &public_key,
        0,
    )
    .unwrap_err();
    assert!(refused.0.contains("challenge"), "{refused}");

    key.flags = UP;
    let no_pin = key.sign(RP, ORIGIN, CHALLENGE);
    let refused = verify_assertion(
        Assertion {
            authenticator_data: &no_pin.authenticator_data,
            client_data_json: &no_pin.client_data_json,
            signature: &no_pin.signature,
        },
        expected(),
        &public_key,
        0,
    )
    .unwrap_err();
    assert!(refused.0.contains("PIN"), "{refused}");
}

/// Registers `key` through the routes from [`ORIGIN`]. Returns the stored row.
async fn register_over_http(h: &Harness, token: &str, key: &FakeKey) -> (StatusCode, Value) {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_registers_signs_and_is_revoked_over_the_routes() {
    let mut key = FakeKey::new(1);
    let mut h = Harness::new().await;
    h.state.security_key_roots = Arc::new(key.roots());
    let laptop = h.setup().await;
    let laptop_id = h.device_id(&laptop).await;

    let (status, row) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    assert_eq!(row["vendor"], "Test Key");
    assert_eq!(row["rpId"], RP);
    let (status, again) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");

    let (_, keys) = h
        .call("GET", "/api/security-keys", Some(&laptop), None)
        .await;
    assert_eq!(keys.as_array().unwrap().len(), 1);
    assert_eq!(h.events("security_key.added").await.len(), 1);

    let page = Page::from_origin(ORIGIN, &[]).unwrap();
    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    let allowed = request.public_key["allowCredentials"].as_array().unwrap();
    assert_eq!(allowed[0]["id"], b64(&key.credential_id));
    let s = key.sign(RP, ORIGIN, &[5; 32]);
    let body = AssertionBody {
        credential_id: b64(&key.credential_id),
        authenticator_data: b64(&s.authenticator_data),
        client_data_json: b64(&s.client_data_json),
        signature: b64(&s.signature),
    };
    let signed = finish_signing(&h.state, &laptop_id, &page, &request.challenge_id, &body)
        .await
        .unwrap();
    assert_eq!(signed.key_id, row["id"].as_str().unwrap());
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
    assert!(
        begin_signing(&h.state, &laptop_id, &elsewhere, [5; 32])
            .await
            .is_err()
    );

    let path = format!("/api/security-keys/{}", row["id"].as_str().unwrap());
    let (status, body) = h.call("DELETE", &path, Some(&laptop), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let refused = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap_err();
    assert!(
        refused.error.contains("no security key"),
        "{}",
        refused.error
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_challenge_works_only_for_the_device_and_page_it_was_issued_to() {
    let mut key = FakeKey::new(1);
    let mut h = Harness::new().await;
    h.state.security_key_roots = Arc::new(key.roots());
    let laptop = h.setup().await;
    let phone = h.login("phone").await;
    let (status, _) = register_over_http(&h, &laptop, &key).await;
    assert_eq!(status, StatusCode::OK);

    let laptop_id = h.device_id(&laptop).await;
    let phone_id = h.device_id(&phone).await;
    let page = Page::from_origin(ORIGIN, &[]).unwrap();
    let other_port = Page::from_origin("http://localhost:1420", &[]).unwrap();
    let request = begin_signing(&h.state, &laptop_id, &page, [5; 32])
        .await
        .unwrap();
    let s = key.sign(RP, ORIGIN, &[5; 32]);
    let body = AssertionBody {
        credential_id: b64(&key.credential_id),
        authenticator_data: b64(&s.authenticator_data),
        client_data_json: b64(&s.client_data_json),
        signature: b64(&s.signature),
    };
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
async fn registering_needs_a_fresh_admin_on_one_of_the_servers_pages() {
    let key = FakeKey::new(1);
    let mut h = Harness::new().await;
    h.state.security_key_roots = Arc::new(key.roots());
    let laptop = h.setup().await;
    let (_, token) = h.mint(&laptop, "bot", json!(["read", "approve"])).await;

    let (status, body) = h
        .call_from(
            Some(ORIGIN),
            "POST",
            "/api/security-keys/registration",
            Some(&token),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = h
        .call(
            "POST",
            "/api/security-keys/registration",
            Some(&laptop),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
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
}
