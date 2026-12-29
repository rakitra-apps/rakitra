//! Passkeys over the API, with an authenticator in software.

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rakitra_api::{
    ACCOUNT_PASSKEY_CHALLENGE_PATH, ACCOUNT_PASSKEYS_PATH, ErrorCode, PASSKEY_CHALLENGE_PATH,
    PASSKEY_REAUTH_PATH, PASSKEY_SIGN_IN_PATH,
};
use serde_json::{Value, json};

use super::super::session::tests::{Fixture, MINUTE_MS, NOW, bearer, fixture};
use super::super::tests::assert_error;
use crate::login::tests::PASSWORD;
use crate::server::tests::Answer;

/// Where the browser is, through the forward to the local socket.
const ORIGIN: &str = "http://localhost:8080";
const SITE: &str = "localhost";

/// User present and verified.
const VERIFIED: u8 = 0x05;
/// The data carries a new credential.
const ATTESTED: u8 = 0x40;

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut word = [0; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        let word = u32::from_be_bytes(word);
        for at in 0..=chunk.len() {
            let index = (word >> (18 - 6 * at)) & 63;
            text.push(char::from(ALPHABET[index as usize]));
        }
    }
    text
}

struct Authenticator {
    key: EcdsaKeyPair,
    id: [u8; 16],
    user: String,
}

impl Authenticator {
    fn new(id: u8) -> Self {
        Self {
            key: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap(),
            id: [id; 16],
            user: String::new(),
        }
    }

    fn data(&self, site: &str, flags: u8, counter: u32) -> Vec<u8> {
        let mut data = digest(&SHA256, site.as_bytes()).as_ref().to_vec();
        data.push(flags);
        data.extend_from_slice(&counter.to_be_bytes());
        data
    }

    fn client(kind: &str, options: &Value, origin: &str) -> Vec<u8> {
        let challenge = &options["publicKey"]["challenge"];
        json!({"type": kind, "challenge": challenge, "origin": origin})
            .to_string()
            .into_bytes()
    }

    /// What `navigator.credentials.create` answers to `options`.
    fn register(&mut self, options: &Value, origin: &str) -> Value {
        self.user = options["publicKey"]["user"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut data = self.data(SITE, VERIFIED | ATTESTED, 1);
        data.extend_from_slice(&[0; 16]);
        data.extend_from_slice(&[0, 16]);
        data.extend_from_slice(&self.id);
        // A COSE key: EC2, ES256, P-256, x, y.
        let point = self.key.public_key().as_ref();
        data.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01]);
        data.extend_from_slice(&[0x21, 0x58, 0x20]);
        data.extend_from_slice(&point[1..33]);
        data.extend_from_slice(&[0x22, 0x58, 0x20]);
        data.extend_from_slice(&point[33..65]);
        // {"fmt": "none", "attStmt": {}, "authData": data}
        let mut object = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x59".to_vec();
        object.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
        object.extend_from_slice(&data);
        json!({
            "id": base64url(&self.id),
            "rawId": base64url(&self.id),
            "type": "public-key",
            "response": {
                "attestationObject": base64url(&object),
                "clientDataJSON": base64url(&Self::client("webauthn.create", options, origin)),
            },
            "extensions": {},
        })
    }

    /// What `navigator.credentials.get` answers to `options`.
    fn sign(&self, options: &Value, origin: &str, counter: u32) -> Value {
        let data = self.data(SITE, VERIFIED, counter);
        let client = Self::client("webauthn.get", options, origin);
        let mut signed = data.clone();
        signed.extend_from_slice(digest(&SHA256, &client).as_ref());
        let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        json!({
            "id": base64url(&self.id),
            "rawId": base64url(&self.id),
            "type": "public-key",
            "response": {
                "authenticatorData": base64url(&data),
                "clientDataJSON": base64url(&client),
                "signature": base64url(signature.as_ref()),
                "userHandle": self.user,
            },
            "extensions": {},
        })
    }
}

async fn post(f: &Fixture, target: &str, auth: &[(&str, String)], body: Option<&Value>) -> Answer {
    f.send("POST", target, auth, body).await
}

/// A challenge: its id and options.
async fn challenge(f: &Fixture, target: &str, auth: &[(&str, String)]) -> (Value, Value) {
    let answer = post(f, target, auth, None).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let body = answer.json();
    (body["ceremony"].clone(), body["options"].clone())
}

/// Registers `key` as `name` from the session of `auth`.
async fn register(
    f: &Fixture,
    auth: &[(&str, String)],
    key: &mut Authenticator,
    name: &str,
) -> Answer {
    let (ceremony, options) = challenge(f, ACCOUNT_PASSKEY_CHALLENGE_PATH, auth).await;
    let body = json!({
        "name": name,
        "ceremony": ceremony,
        "credential": key.register(&options, ORIGIN),
    });
    post(f, ACCOUNT_PASSKEYS_PATH, auth, Some(&body)).await
}

/// A fixture where `ops` has a passkey, with the session that added it.
async fn enrolled() -> (Fixture, Authenticator, [(&'static str, String); 1]) {
    let f = fixture().await;
    let auth = [bearer(&f.signed_in("bearer").await)];
    let mut key = Authenticator::new(7);
    let added = register(&f, &auth, &mut key, "laptop").await;
    assert_eq!(added.status, 201, "{added:?}");
    (f, key, auth)
}

async fn sign_in(f: &Fixture, ceremony: &Value, credential: Value) -> Answer {
    let body = json!({"ceremony": ceremony, "credential": credential, "transport": "bearer"});
    post(f, PASSKEY_SIGN_IN_PATH, &[], Some(&body)).await
}

#[test]
fn base64url_matches_the_rfc_vectors() {
    let cases = [
        ("", ""),
        ("f", "Zg"),
        ("fo", "Zm8"),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg"),
    ];
    for (bytes, text) in cases {
        assert_eq!(base64url(bytes.as_bytes()), text);
    }
    assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
}

#[tokio::test]
async fn a_registered_passkey_signs_in_without_a_password_and_reauthenticates() {
    let (f, key, _) = enrolled().await;
    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;

    let signed = sign_in(&f, &ceremony, key.sign(&options, ORIGIN, 2)).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let auth = [bearer(&signed)];
    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let body = json!({"ceremony": ceremony, "credential": key.sign(&options, ORIGIN, 3)});
    let raised = post(&f, PASSKEY_REAUTH_PATH, &auth, Some(&body)).await;

    assert_eq!(raised.status, 200, "{raised:?}");
    let listed = f
        .send("GET", ACCOUNT_PASSKEYS_PATH, &[bearer(&raised)], None)
        .await;
    assert_eq!(listed.json()["passkeys"][0]["name"], "laptop");
    assert_eq!(listed.json()["passkeys"][0]["relying_party"], SITE);
}

#[tokio::test]
async fn the_first_passkey_shows_recovery_codes_once_and_a_password_is_no_longer_enough() {
    let f = fixture().await;
    let auth = [bearer(&f.signed_in("bearer").await)];

    let first = register(&f, &auth, &mut Authenticator::new(1), "laptop").await;
    let second = register(&f, &auth, &mut Authenticator::new(2), "phone").await;
    let password = f
        .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}))
        .await;

    assert_eq!(first.json()["recovery_codes"].as_array().unwrap().len(), 10);
    assert_eq!(second.json()["recovery_codes"], json!([]));
    assert_error(&password, ErrorCode::SecondFactorRequired);
}

#[tokio::test]
async fn an_answer_works_once_in_time_from_the_right_site_with_a_counter_that_grows() {
    let (f, key, _) = enrolled().await;

    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let answer = key.sign(&options, ORIGIN, 5);
    let used = sign_in(&f, &ceremony, answer.clone()).await;
    let replayed = sign_in(&f, &ceremony, answer).await;

    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let lookalike = sign_in(&f, &ceremony, key.sign(&options, "http://evil.example", 6)).await;

    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let cloned = sign_in(&f, &ceremony, key.sign(&options, ORIGIN, 5)).await;

    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let mut forger = Authenticator::new(7);
    forger.user.clone_from(&key.user);
    let forged = sign_in(&f, &ceremony, forger.sign(&options, ORIGIN, 9)).await;

    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    f.at(NOW + 5 * MINUTE_MS);
    let late = sign_in(&f, &ceremony, key.sign(&options, ORIGIN, 10)).await;

    let garbage = sign_in(&f, &json!("unknown"), json!({})).await;

    assert_eq!(used.status, 200, "{used:?}");
    for refused in [replayed, lookalike, cloned, forged, late, garbage] {
        assert_error(&refused, ErrorCode::SignInFailed);
    }
}

#[tokio::test]
async fn registration_refuses_bad_names_taken_names_and_foreign_challenges() {
    let (f, _, auth) = enrolled().await;
    let mut key = Authenticator::new(8);

    let empty = register(&f, &auth, &mut key, "").await;
    let taken = register(&f, &auth, &mut key, "laptop").await;
    let (_, options) = challenge(&f, ACCOUNT_PASSKEY_CHALLENGE_PATH, &auth).await;
    let (signing, _) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let body = json!({
        "name": "phone",
        "ceremony": signing,
        "credential": key.register(&options, ORIGIN),
    });
    let wrong_kind = post(&f, ACCOUNT_PASSKEYS_PATH, &auth, Some(&body)).await;
    let signed_out = post(&f, ACCOUNT_PASSKEY_CHALLENGE_PATH, &[], None).await;

    assert_error(&empty, ErrorCode::BadRequest);
    assert_error(&taken, ErrorCode::Conflict);
    assert_error(&wrong_kind, ErrorCode::CodeRejected);
    assert_error(&signed_out, ErrorCode::Unauthorized);
}

#[tokio::test]
async fn options_ask_for_a_discoverable_credential() {
    let f = fixture().await;
    let auth = [bearer(&f.signed_in("bearer").await)];

    let (_, options) = challenge(&f, ACCOUNT_PASSKEY_CHALLENGE_PATH, &auth).await;

    let selection = &options["publicKey"]["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "required", "{options}");
    assert_eq!(selection["requireResidentKey"], true, "{options}");
}

#[tokio::test]
async fn a_deleted_passkey_no_longer_signs_in() {
    let (f, key, auth) = enrolled().await;
    let listed = f.send("GET", ACCOUNT_PASSKEYS_PATH, &auth, None).await;
    let path = format!(
        "{ACCOUNT_PASSKEYS_PATH}/{}",
        listed.json()["passkeys"][0]["id"].as_str().unwrap()
    );

    let deleted = f.send("DELETE", &path, &auth, None).await;
    let again = f.send("DELETE", &path, &auth, None).await;
    let (ceremony, options) = challenge(&f, PASSKEY_CHALLENGE_PATH, &[]).await;
    let gone = sign_in(&f, &ceremony, key.sign(&options, ORIGIN, 2)).await;

    assert_eq!(deleted.status, 204, "{deleted:?}");
    assert_error(&again, ErrorCode::NotFound);
    assert_error(&gone, ErrorCode::SignInFailed);
}
