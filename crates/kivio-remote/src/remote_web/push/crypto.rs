//! RFC 8291 single-record aes128gcm and RFC 8292 VAPID. The signing key
//! persists on this host. Every message uses a fresh, unrelated ECDH key.
use super::Keys;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM},
    agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256},
    error::Unspecified,
    hkdf::{self, Salt, HKDF_SHA256},
    rand::{SecureRandom, SystemRandom},
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::json;

pub(super) fn generate() -> Result<String, Unspecified> {
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())?;
    Ok(B64.encode(pkcs8.as_ref()))
}

fn signing_key(secret: &str) -> Result<EcdsaKeyPair, Unspecified> {
    let pkcs8 = B64.decode(secret).map_err(|_| Unspecified)?;
    EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        &pkcs8,
        &SystemRandom::new(),
    )
    .map_err(|_| Unspecified)
}

pub(super) fn public(secret: &str) -> Result<String, Unspecified> {
    Ok(B64.encode(signing_key(secret)?.public_key()))
}

pub(super) fn vapid(secret: &str, audience: &str, now_secs: i64) -> Result<String, Unspecified> {
    let key = signing_key(secret)?;
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = json!({
        "aud":audience,"exp":now_secs+3600,
        "sub":"https://github.com/kivio-app/kivio/issues"
    });
    let input = format!("{header}.{}", B64.encode(claims.to_string()));
    let signature = key.sign(&SystemRandom::new(), input.as_bytes())?;
    Ok(format!(
        "vapid t={input}.{}, k={}",
        B64.encode(signature),
        B64.encode(key.public_key())
    ))
}

struct Length(usize);
impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive(
    shared: &[u8],
    auth: &[u8],
    salt: &[u8],
    user: &[u8],
    server: &[u8],
) -> Result<([u8; 16], [u8; 12]), Unspecified> {
    let auth_prk = Salt::new(HKDF_SHA256, auth).extract(shared);
    let mut ikm = [0; 32];
    auth_prk
        .expand(&[b"WebPush: info\0", user, server], Length(32))?
        .fill(&mut ikm)?;
    let prk = Salt::new(HKDF_SHA256, salt).extract(&ikm);
    let mut cek = [0; 16];
    let mut nonce = [0; 12];
    prk.expand(&[b"Content-Encoding: aes128gcm\0"], Length(16))?
        .fill(&mut cek)?;
    prk.expand(&[b"Content-Encoding: nonce\0"], Length(12))?
        .fill(&mut nonce)?;
    Ok((cek, nonce))
}

fn decode<const N: usize>(key: &str) -> Result<[u8; N], Unspecified> {
    B64.decode(key)
        .map_err(|_| Unspecified)?
        .try_into()
        .map_err(|_| Unspecified)
}

fn agree(
    keys: &Keys,
    salt: &[u8; 16],
) -> Result<([u8; 16], [u8; 12], ring::agreement::PublicKey), Unspecified> {
    let user = decode::<65>(&keys.p256dh)?;
    if user[0] != 4 {
        return Err(Unspecified);
    }
    let auth = decode::<16>(&keys.auth)?;
    let ephemeral = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())?;
    let public = ephemeral.compute_public_key()?;
    let peer = UnparsedPublicKey::new(&ECDH_P256, user);
    let (cek, nonce) = agree_ephemeral(ephemeral, &peer, |secret| {
        derive(secret, &auth, salt, &user, public.as_ref())
    })??;
    Ok((cek, nonce, public))
}

pub(super) fn valid(keys: &Keys) -> bool {
    keys.p256dh.len() == 87 && keys.auth.len() == 22 && agree(keys, &[0; 16]).is_ok()
}

pub(super) fn seal(keys: &Keys, plaintext: &[u8]) -> Result<Vec<u8>, Unspecified> {
    // 86-byte header + one delimiter + the GCM tag fit the 4096-byte limit.
    if plaintext.len() > 3993 {
        return Err(Unspecified);
    }
    let mut salt = [0; 16];
    SystemRandom::new().fill(&mut salt)?;
    let (cek, nonce, server) = agree(keys, &salt)?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek)?);
    let mut record = plaintext.to_vec();
    record.push(2);
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::empty(),
        &mut record,
    )?;
    let mut body = Vec::with_capacity(86 + record.len());
    body.extend(salt);
    body.extend(4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(server.as_ref());
    body.extend(record);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8291_appendix_a_key_and_nonce() {
        let info=B64.decode(concat!(
            "V2ViUHVzaDogaW5mbwAEJXGyvs3942BVGq8e0PTNNmwRzr5VX4m8t7GGpTM5FzFo7OLr4BhZe9MEebhuPI-OztV3",
            "ylkYfpJGmQ22ggCLDgT-M_SrDepxkU21WCP3O1SUj0EwbZIHMtu5pZpTKGSCIA5Zent7wmC6HCJ5mFgJkuk5cwAvMBKiiujwa7t45ewP"
        )).unwrap();
        let (key, nonce) = derive(
            &B64.decode("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs")
                .unwrap(),
            &B64.decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap(),
            &B64.decode("DGv6ra1nlYgDCS1FRnbzlw").unwrap(),
            &info[14..79],
            &info[79..],
        )
        .unwrap();
        assert_eq!(B64.encode(key), "oIhVW04MRdy2XN9CiKLxTg");
        assert_eq!(B64.encode(nonce), "4h_95klXJ5E_qnoN");
    }

    #[test]
    fn subscriber_decrypts_single_record_and_verifies_the_distinct_vapid_signer() {
        use ring::signature::{UnparsedPublicKey as Verifier, ECDSA_P256_SHA256_FIXED};
        let client = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = client.compute_public_key().unwrap();
        let keys = Keys {
            auth: B64.encode([7; 16]),
            p256dh: B64.encode(public.as_ref()),
        };
        let secret = generate().unwrap();
        let audience = "https://web.push.apple.com";
        let auth = vapid(&secret, audience, 1234).unwrap();
        let (jwt, k) = auth
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        let (signed, sig) = jwt.rsplit_once('.').unwrap();
        let signer = B64.decode(k).unwrap();
        Verifier::new(&ECDSA_P256_SHA256_FIXED, &signer)
            .verify(signed.as_bytes(), &B64.decode(sig).unwrap())
            .unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&B64.decode(signed.split_once('.').unwrap().1).unwrap())
                .unwrap();
        assert_eq!(claims["aud"], audience);
        assert_eq!(claims["exp"], 4834);
        let text = br#"{"kind":"completed"}"#;
        let mut body = seal(&keys, text).unwrap();
        assert_ne!(body, seal(&keys, text).unwrap());
        assert_eq!(body[16..20], 4096u32.to_be_bytes());
        assert_eq!(body[20], 65);
        let server = &body[21..86];
        assert_ne!(server, signer.as_slice());
        let peer = UnparsedPublicKey::new(&ECDH_P256, server);
        let (key, nonce) = agree_ephemeral(client, &peer, |secret| {
            derive(secret, &[7; 16], &body[..16], public.as_ref(), server)
        })
        .unwrap()
        .unwrap();
        let cipher = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &key).unwrap());
        let decoded = cipher
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut body[86..],
            )
            .unwrap();
        assert_eq!(decoded.strip_suffix(&[2]).unwrap(), text);
    }
}
