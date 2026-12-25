use super::*;
use base64::engine::general_purpose::STANDARD;
use ring::digest::{digest, SHA256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    key_id: String,
    team_id: String,
    bundle_id: String,
    environment: String,
    private_key_pem: String,
}

pub(super) struct Token {
    identity: Vec<u8>,
    expires: i64,
    value: String,
}

impl Config {
    pub(super) fn load(state: &AppState) -> Option<Self> {
        if std::env::var("KIVIO_LINK_APNS").as_deref() != Ok("1") {
            return None;
        }
        let file = state
            .config
            .signing_key_path
            .with_file_name("mobile-apns.json");
        signer::set_file_0600(&file).ok()?;
        let config: Self = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        if !config.valid() || config.key().is_err() {
            return None;
        }
        Some(config)
    }
    pub(super) fn accepts(&self, request: &Registration) -> bool {
        request.bundle_id.as_deref() == Some(self.bundle_id.as_str())
            && request.environment.as_deref() == Some(self.environment.as_str())
    }
    fn valid(&self) -> bool {
        let id = |s: &str| {
            s.len() == 10
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        };
        id(&self.key_id)
            && id(&self.team_id)
            && (1..=150).contains(&self.bundle_id.len())
            && self
                .bundle_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            && matches!(self.environment.as_str(), "development" | "production")
    }
    fn key(&self) -> Result<EcdsaKeyPair, ApiError> {
        let der = STANDARD
            .decode(
                self.private_key_pem
                    .lines()
                    .filter(|l| !l.starts_with("-----"))
                    .collect::<String>(),
            )
            .map_err(|_| unavailable())?;
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &SystemRandom::new())
            .map_err(|_| unavailable())
    }
    fn token(&self, cache: &mut Option<Token>, now: i64) -> Result<String, ApiError> {
        let identity = digest(
            &SHA256,
            format!("{}:{}:{}", self.key_id, self.team_id, self.private_key_pem).as_bytes(),
        );
        if let Some(saved) = cache {
            if saved.expires > now && saved.identity == identity.as_ref() {
                return Ok(saved.value.clone());
            }
        }
        let header = json!({"alg":"ES256","kid":self.key_id});
        let claims = json!({"iss":self.team_id,"iat":now});
        let input = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(claims.to_string())
        );
        let signature = self
            .key()?
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| unavailable())?;
        let value = format!("{input}.{}", B64.encode(signature));
        *cache = Some(Token {
            identity: identity.as_ref().to_vec(),
            expires: now + 2400,
            value: value.clone(),
        });
        Ok(value)
    }
    pub(super) fn request(
        &self,
        client: &reqwest::Client,
        cache: &mut Option<Token>,
        route: &Route,
        event: &Event,
        now: i64,
        ttl: i64,
    ) -> Result<reqwest::RequestBuilder, ApiError> {
        let origin = if self.environment == "production" {
            "https://api.push.apple.com"
        } else {
            "https://api.sandbox.push.apple.com"
        };
        if !valid_device(&route.endpoint)
            || route.bundle_id != self.bundle_id
            || route.environment_kind != self.environment
        {
            return Err(disabled());
        }
        let token = self.token(cache, now)?;
        let notice = Uuid::parse_str(&event.notice).map_err(|_| invalid())?;
        let is_dismiss = event.kind == "dismiss";
        Ok(client
            .post(format!("{origin}/3/device/{}", route.endpoint))
            .version(reqwest::Version::HTTP_2)
            .bearer_auth(token)
            .header(
                "apns-id",
                if is_dismiss {
                    Uuid::new_v4().to_string()
                } else {
                    notice.to_string()
                },
            )
            .header("apns-topic", &self.bundle_id)
            .header(
                "apns-push-type",
                if is_dismiss { "background" } else { "alert" },
            )
            .header("apns-priority", if is_dismiss { "5" } else { "10" })
            .header("apns-expiration", (now + ttl).to_string())
            .header("apns-collapse-id", notice.simple().to_string())
            .json(&message(route, event)))
    }
}

pub(super) fn valid_device(raw: &str) -> bool {
    (32..=512).contains(&raw.len())
        && raw.len().is_multiple_of(2)
        && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

fn message(route: &Route, event: &Event) -> Value {
    if event.kind == "dismiss" {
        return json!({
            "aps": { "content-available": 1 },
            "route": route.id,
            "notice": event.notice,
            "kind": "dismiss",
        });
    }
    let zh = route.zh;
    let body = match event.kind.as_str() {
        "completed" => {
            if zh {
                "任务完成"
            } else {
                "Task completed"
            }
        }
        "failed" => {
            if zh {
                "任务失败"
            } else {
                "Task failed"
            }
        }
        "interrupted" => {
            if zh {
                "任务已中断"
            } else {
                "Task interrupted"
            }
        }
        _ => {
            if zh {
                "有待处理的问题"
            } else {
                "Your input is needed"
            }
        }
    };
    json!({"aps":{"alert":{"title":"Kivio","body":body},"sound":"default"},"route":route.id,"notice":event.notice})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signing_key_is_private_provider_jwt_is_reused_and_rotates() {
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let config = Config {
            key_id: "ABCD123456".into(),
            team_id: "TEAM123456".into(),
            bundle_id: "app.kivio.mobile".into(),
            environment: "development".into(),
            private_key_pem: STANDARD.encode(key.as_ref()),
        };
        assert!(config.valid());
        let mut cache = None;
        let jwt = config.token(&mut cache, 100).unwrap();
        let (input, sig) = jwt.rsplit_once('.').unwrap();
        let public = config.key().unwrap();
        let verifier = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            public.public_key(),
        );
        verifier
            .verify(input.as_bytes(), &B64.decode(sig).unwrap())
            .unwrap();
        assert_eq!(jwt, config.token(&mut cache, 2400).unwrap());
        assert_ne!(jwt, config.token(&mut cache, 2600).unwrap());
        assert!(!valid_device("https://push.example.invalid/token"));
        assert!(valid_device(&"01".repeat(32)));
    }
}
