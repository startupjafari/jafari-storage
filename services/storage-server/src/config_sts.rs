//! The data-plane STS endpoint (`[sts]`): `AssumeRoleWithWebIdentity`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use storage_core::types::{TenantId, UserId};

/// Temporary credentials for holders of an OpenID Connect token. Off by
/// default.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StsConfig {
    pub enabled: bool,
    /// Issuer of the web identity tokens, exactly as in their `iss` (HTTPS;
    /// HTTP on loopback only).
    pub issuer: String,
    /// Accepted `aud` values (required: the client ids the tokens are for).
    pub audiences: Vec<String>,
    /// Claim naming the user in `subject_roles` and `oidc-user` bindings.
    pub user_claim: String,
    /// Claim (dotted path) holding the groups; empty = no groups.
    pub groups_claim: String,
    /// User claim value → RBAC roles it may assume.
    pub subject_roles: BTreeMap<String, Vec<String>>,
    /// Group → RBAC roles its members may assume.
    pub group_roles: BTreeMap<String, Vec<String>>,
    /// Also let users assume the roles bound to them or their groups
    /// (`oidc-user` / `oidc-group` bindings). Only when `issuer` is the
    /// admin plane's provider: bindings name users of that provider.
    pub use_bindings: bool,
    /// Bounds and default of `DurationSeconds`.
    pub min_duration_secs: u64,
    pub max_duration_secs: u64,
    pub default_duration_secs: u64,
    /// Active sessions one subject may hold at once.
    pub max_sessions_per_subject: u32,
    /// Requests per second (and burst) per client address; 0 = unlimited.
    pub requests_per_second: u32,
    pub burst: u32,
    /// Largest request body (or query string).
    pub max_request_bytes: usize,
    /// Accepted JWS algorithms; empty = every asymmetric one.
    pub algorithms: Vec<String>,
    pub clock_skew_secs: u64,
    pub jwks_ttl_secs: u64,
    /// Unknown key ids refetch the JWKS at most this often.
    pub jwks_min_refresh_secs: u64,
    pub timeout_secs: u64,
    /// Extra CA certificates (PEM) for the provider.
    pub ca_file: Option<PathBuf>,
}

impl Default for StsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: String::new(),
            audiences: Vec::new(),
            user_claim: "sub".into(),
            groups_claim: "groups".into(),
            subject_roles: BTreeMap::new(),
            group_roles: BTreeMap::new(),
            use_bindings: false,
            min_duration_secs: 900,
            max_duration_secs: 43_200,
            default_duration_secs: 3600,
            max_sessions_per_subject: 100,
            requests_per_second: 5,
            burst: 20,
            max_request_bytes: 32 * 1024,
            algorithms: Vec::new(),
            clock_skew_secs: 60,
            jwks_ttl_secs: 3600,
            jwks_min_refresh_secs: 30,
            timeout_secs: 10,
            ca_file: None,
        }
    }
}

impl StsConfig {
    /// The STS service, or `None` when disabled. Sessions act in `tenant`
    /// as `user` (standalone mode: the default tenant and its root user).
    pub fn service(
        &self,
        tenant: &TenantId,
        user: &UserId,
    ) -> anyhow::Result<Option<std::sync::Arc<storage_auth::sts::StsService>>> {
        use storage_auth::oidc::{DEFAULT_ALGORITHMS, OidcSettings, parse_algorithm};
        if !self.enabled {
            return Ok(None);
        }
        let algorithms = if self.algorithms.is_empty() {
            DEFAULT_ALGORITHMS.to_vec()
        } else {
            self.algorithms
                .iter()
                .map(|name| {
                    parse_algorithm(name).ok_or_else(|| {
                        anyhow::anyhow!(
                            "sts.algorithms: '{name}' is not an asymmetric JWS algorithm"
                        )
                    })
                })
                .collect::<anyhow::Result<_>>()?
        };
        let map = |m: &BTreeMap<String, Vec<String>>| {
            m.iter()
                .map(|(k, roles)| (k.clone(), roles.clone()))
                .collect()
        };
        let service = storage_auth::sts::StsService::new(storage_auth::sts::StsSettings {
            oidc: OidcSettings {
                issuer: self.issuer.clone(),
                client_id: String::new(),
                client_secret: None,
                audiences: self.audiences.clone(),
                redirect_url: String::new(),
                scopes: Vec::new(),
                user_claim: self.user_claim.clone(),
                name_claim: self.user_claim.clone(),
                groups_claim: Some(self.groups_claim.clone()).filter(|c| !c.is_empty()),
                clock_skew: Duration::from_secs(self.clock_skew_secs),
                algorithms,
                jwks_ttl: Duration::from_secs(self.jwks_ttl_secs),
                jwks_min_refresh: Duration::from_secs(self.jwks_min_refresh_secs),
                timeout: Duration::from_secs(self.timeout_secs),
                ca_file: self.ca_file.clone(),
            },
            tenant_id: tenant.clone(),
            user_id: user.clone(),
            subject_roles: map(&self.subject_roles),
            group_roles: map(&self.group_roles),
            use_bindings: self.use_bindings,
            min_duration: Duration::from_secs(self.min_duration_secs),
            max_duration: Duration::from_secs(self.max_duration_secs),
            default_duration: Duration::from_secs(self.default_duration_secs),
            max_sessions_per_subject: self.max_sessions_per_subject,
            requests_per_second: self.requests_per_second,
            burst: self.burst,
            max_request_bytes: self.max_request_bytes,
        })
        .context("sts")?;
        Ok(Some(std::sync::Arc::new(service)))
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if self.issuer.is_empty() {
            bail!("sts.issuer is required when sts.enabled = true");
        }
        if self.audiences.is_empty() || self.audiences.iter().any(String::is_empty) {
            bail!("sts.audiences must list the accepted aud values");
        }
        if self.user_claim.is_empty() {
            bail!("sts.user_claim must not be empty");
        }
        if self.min_duration_secs == 0
            || self.max_duration_secs > 43_200
            || !(self.min_duration_secs..=self.max_duration_secs)
                .contains(&self.default_duration_secs)
        {
            bail!(
                "sts durations must satisfy 1 <= min_duration_secs <= default_duration_secs \
                 <= max_duration_secs <= 43200"
            );
        }
        if self.max_sessions_per_subject == 0 {
            bail!("sts.max_sessions_per_subject must be at least 1");
        }
        if !(1024..=1024 * 1024).contains(&self.max_request_bytes) {
            bail!("sts.max_request_bytes must be 1024-1048576");
        }
        if self.clock_skew_secs > 600 {
            bail!("sts.clock_skew_secs must be at most 600");
        }
        if self.jwks_ttl_secs == 0 || self.timeout_secs == 0 {
            bail!("sts.jwks_ttl_secs and timeout_secs must be > 0");
        }
        if self.subject_roles.is_empty() && self.group_roles.is_empty() && !self.use_bindings {
            bail!(
                "sts: nobody may assume a role; set sts.subject_roles, sts.group_roles \
                 or sts.use_bindings"
            );
        }
        for (what, map) in [
            ("subject_roles", &self.subject_roles),
            ("group_roles", &self.group_roles),
        ] {
            for (key, roles) in map {
                for role in roles {
                    storage_core::rbac::validate_role_name(role)
                        .map_err(|e| anyhow::anyhow!("sts.{what}.{key}: {e}"))?;
                }
            }
        }
        // Builds the validator (URL checks, algorithms) without contacting
        // the provider.
        self.service(
            &TenantId::from_raw("ten_check"),
            &UserId::from_raw("usr_check"),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use figment::Figment;
    use figment::providers::{Format, Serialized, Toml};

    use crate::config::Config;

    fn parse(toml: &str) -> Config {
        Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::string(toml))
            .extract()
            .unwrap()
    }

    #[test]
    fn sts_section_parses_and_validates() {
        let config = parse(
            r#"
            [sts]
            enabled = true
            issuer = "https://token.actions.githubusercontent.com"
            audiences = ["jafari-storage"]
            max_duration_secs = 7200
            [sts.subject_roles]
            "repo:example/app:ref:refs/heads/main" = ["ci-uploader"]
            [sts.group_roles]
            "storage-readers" = ["read-only"]
            "#,
        );
        config.validate().unwrap();
        let service = config
            .sts
            .service(
                &storage_core::types::TenantId::from_raw("ten_default"),
                &storage_core::types::UserId::from_raw("usr_root"),
            )
            .unwrap()
            .expect("enabled");
        assert_eq!(service.settings().max_duration.as_secs(), 7200);
        assert_eq!(
            service.settings().subject_roles["repo:example/app:ref:refs/heads/main"],
            ["ci-uploader"]
        );
        assert!(
            Config::default()
                .sts
                .service(
                    &storage_core::types::TenantId::from_raw("t"),
                    &storage_core::types::UserId::from_raw("u"),
                )
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sts_section_rejects_unusable_settings() {
        let valid = || {
            let mut config = Config::default();
            config.sts.enabled = true;
            config.sts.issuer = "https://id.example.com".into();
            config.sts.audiences = vec!["jafari".into()];
            config.sts.group_roles = [("g".to_owned(), vec!["read-only".to_owned()])].into();
            config
        };
        valid().validate().unwrap();
        type Change = fn(&mut super::StsConfig);
        let cases: [(Change, &str); 9] = [
            (|s| s.audiences.clear(), "audiences are required"),
            (
                |s| s.issuer = "http://id.example.com".into(),
                "plain HTTP off loopback",
            ),
            (|s| s.group_roles.clear(), "nobody could assume anything"),
            (
                |s| s.group_roles = [("g".to_owned(), vec!["Bad Role".to_owned()])].into(),
                "invalid role name",
            ),
            (|s| s.default_duration_secs = 100_000, "default above max"),
            (|s| s.max_duration_secs = 50_000, "longer than 12 hours"),
            (|s| s.min_duration_secs = 0, "zero minimum"),
            (|s| s.max_sessions_per_subject = 0, "no sessions at all"),
            (
                |s| s.algorithms = vec!["HS256".into()],
                "symmetric algorithm",
            ),
        ];
        for (change, why) in cases {
            let mut config = valid();
            change(&mut config.sts);
            assert!(config.validate().is_err(), "{why}");
        }
    }

    #[test]
    fn the_shipped_default_toml_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/default.toml");
        let text = std::fs::read_to_string(path).unwrap();
        let config = parse(&text);
        config.validate().unwrap();
        assert!(!config.sts.enabled);
        assert_eq!(config.sts.default_duration_secs, 3600);
    }
}
