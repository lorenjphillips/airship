use super::document::{error, lookup};
use airship_protocol::public::{ErrorRecord, Warning};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub enum Limit {
    Tokens(u64),
    Percent(f64),
}

impl Limit {
    pub fn parse_value(value: &Value) -> Result<Self, ErrorRecord> {
        if let Some(tokens) = value.as_u64() {
            return Self::tokens(tokens);
        }
        if let Some(value) = value.as_str() {
            return Self::parse(value);
        }
        if let Some(value) = value.as_f64().filter(|value| *value > 0.0 && *value < 1.0) {
            return Self::fraction(value);
        }
        Err(error("invalid_ctx_limit", "invalid context limit"))
    }

    pub fn parse(value: &str) -> Result<Self, ErrorRecord> {
        if let Some(percent) = value.strip_suffix('%') {
            return percent
                .parse::<f64>()
                .map_err(|_| error("invalid_ctx_limit", "invalid percentage"))
                .and_then(Self::percent);
        }
        if let Ok(fraction) = value.parse::<f64>()
            && fraction > 0.0
            && fraction < 1.0
        {
            return Self::fraction(fraction);
        }
        let (number, multiplier) = value
            .strip_suffix('k')
            .map_or((value, 1), |number| (number, 1000));
        number
            .parse::<u64>()
            .ok()
            .and_then(|number| number.checked_mul(multiplier))
            .ok_or_else(|| error("invalid_ctx_limit", "invalid token count"))
            .and_then(Self::tokens)
    }

    fn tokens(tokens: u64) -> Result<Self, ErrorRecord> {
        if tokens < 50_000 {
            return Err(error(
                "invalid_ctx_limit",
                "context limit must be at least 50000 tokens",
            ));
        }
        Ok(Self::Tokens(tokens))
    }

    fn fraction(fraction: f64) -> Result<Self, ErrorRecord> {
        Self::percent((fraction * 1e8).round() / 1e6)
    }

    fn percent(percent: f64) -> Result<Self, ErrorRecord> {
        if !percent.is_finite() || percent < 1.0 || percent > 95.0 {
            return Err(error(
                "invalid_ctx_limit",
                "context percentage must be between 1 and 95",
            ));
        }
        Ok(Self::Percent(percent))
    }

    fn resolve(self, window: Option<u64>, ceiling: Option<u64>) -> Result<u64, ErrorRecord> {
        let tokens = match self {
            Self::Tokens(tokens) => tokens,
            Self::Percent(percent) => {
                let window = window.ok_or_else(|| {
                    let mut failure = error("invalid_ctx_limit","a percentage requires a known context window");
                    failure.hint = Some("wait for a session observation or configure models.<runtime>.windows.<model>".into());
                    failure
                })?;
                (window as f64 * percent / 100.0).floor() as u64
            }
        };
        if tokens < 50_000 || ceiling.is_some_and(|ceiling| tokens > ceiling) {
            let mut failure = error(
                "invalid_ctx_limit",
                "context limit is outside the valid range",
            );
            failure.details = json!({"min":50000,"max":ceiling});
            return Err(failure);
        }
        Ok(tokens)
    }
}

pub(super) fn valid_percent(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|percent| Limit::percent(percent).is_ok())
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Saved {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub model_source: String,
    pub effort_source: String,
    pub context: Option<Limit>,
    pub context_source: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context: Option<Limit>,
    pub environment_context: Option<Limit>,
}

pub struct RuntimePolicy<'a> {
    pub efforts: &'a [String],
    pub default_percent: Option<f64>,
    pub window: Option<u64>,
    pub window_source: &'a str,
    pub ceiling: Option<u64>,
    pub roster: &'a [RosterModel],
}

pub struct RosterModel {
    pub id: String,
    pub window: Option<u64>,
    pub efforts: Vec<String>,
}

pub struct Request<'a> {
    pub config: &'a Value,
    pub host: &'a str,
    pub runtime: &'a str,
    pub role: &'a str,
    pub tier: Option<&'a str>,
    pub framework_tier: Option<&'a Value>,
    pub overrides: &'a Overrides,
    pub saved: Option<&'a Saved>,
    pub moving: bool,
    pub policy: RuntimePolicy<'a>,
}

pub struct Resolved {
    pub saved: Saved,
    pub window: Option<u64>,
    pub window_source: String,
    pub context_limit: Option<u64>,
    pub warnings: Vec<Warning>,
}

impl Request<'_> {
    pub fn model(&self) -> Option<String> {
        self.field("model", self.overrides.model.as_deref()).0
    }

    pub fn resolve(&self) -> Result<Resolved, ErrorRecord> {
        self.resolve_with_deferred_percentage(false)
    }

    pub(crate) fn resolve_with_deferred_percentage(
        &self,
        defer_percentage: bool,
    ) -> Result<Resolved, ErrorRecord> {
        let (model, model_source) = self.field("model", self.overrides.model.as_deref());
        let (effort, effort_source) = self.field("effort", self.overrides.effort.as_deref());
        let roster = model
            .as_deref()
            .and_then(|model| self.policy.roster.iter().find(|entry| entry.id == model));
        let efforts = roster
            .filter(|entry| !entry.efforts.is_empty())
            .map_or(self.policy.efforts, |entry| entry.efforts.as_slice());
        if effort
            .as_ref()
            .is_some_and(|effort| !efforts.contains(effort))
        {
            let mut failure = error(
                "invalid_effort",
                "effort is not supported by the resolved model",
            );
            failure.details = json!({"valid":efforts});
            return Err(failure);
        }
        let configured_window = model.as_ref().and_then(|model| {
            self.config["hosts"][self.host]["models"][self.runtime]["windows"][model]
                .as_u64()
                .or_else(|| self.config["models"][self.runtime]["windows"][model].as_u64())
        });
        let (window, window_source) = if let Some(window) = self
            .policy
            .window
            .filter(|_| self.policy.window_source == "observed")
        {
            (Some(window), "observed".to_owned())
        } else if let Some(window) = configured_window {
            (Some(window), "config".to_owned())
        } else if let Some(window) = roster.and_then(|entry| entry.window) {
            (Some(window), "roster".to_owned())
        } else {
            (self.policy.window, self.policy.window_source.to_owned())
        };
        let (mut context, context_source) = self.context()?;
        if self.saved.is_some()
            && !(self.moving
                && context_source
                    .as_deref()
                    .is_some_and(|source| source == "explicit" || source == "environment"))
            && self.overrides.context.is_none()
            && self.overrides.environment_context.is_none()
            && let (Some(Limit::Tokens(tokens)), Some(ceiling)) =
                (context, self.policy.ceiling.or(window))
            && tokens > ceiling
        {
            context = Some(Limit::Tokens(ceiling));
        }
        let mut warnings = Vec::new();
        if let Some(model) = model.as_ref().filter(|_| roster.is_none()) {
            warnings.push(Warning {
                code: "model_unverified".into(),
                message: format!("{model} is not in the {} roster", self.runtime),
                hint: Some(format!(
                    "airship models ls --runtime {} --refresh",
                    self.runtime
                )),
            });
        }
        let unresolved_percentage = (self.moving || defer_percentage)
            && window.is_none()
            && matches!(context, Some(Limit::Percent(_)))
            && self.overrides.context.is_none()
            && self.overrides.environment_context.is_none();
        let context_limit = if unresolved_percentage {
            warnings.push(Warning {
                code: "model_unverified".into(),
                message: "the context ceiling could not be checked".into(),
                hint: Some(if self.moving {
                    "Configure the destination model window or choose --ctx-limit N".into()
                } else {
                    "Use --ctx-limit N to set a token limit before the model window is known".into()
                }),
            });
            None
        } else {
            context
                .map(|limit| limit.resolve(window, self.policy.ceiling.or(window)))
                .transpose()?
        };
        if context_limit.is_some() && window.is_none() {
            warnings.push(Warning {
                code: "model_unverified".into(),
                message: "the context ceiling could not be checked".into(),
                hint: None,
            });
        }
        let context_source = match context {
            Some(Limit::Percent(percent)) => Some(format!("derived:{percent}%")),
            _ => context_source,
        };
        Ok(Resolved {
            saved: Saved {
                model,
                effort,
                model_source,
                effort_source,
                context,
                context_source,
            },
            window,
            window_source,
            context_limit,
            warnings,
        })
    }

    fn field(&self, field: &str, explicit: Option<&str>) -> (Option<String>, String) {
        if let Some(value) = explicit {
            return (Some(value.into()), "explicit".into());
        }
        if let Some(saved) = self.saved {
            let (value, source) = if field == "model" {
                (&saved.model, &saved.model_source)
            } else {
                (&saved.effort, &saved.effort_source)
            };
            if !self.moving || source == "explicit" || source.starts_with("tier-option:") {
                return (value.clone(), source.clone());
            }
        }
        let tier = self.tier.or_else(|| {
            self.saved.filter(|_| self.moving).and_then(|saved| {
                let source = if field == "model" {
                    &saved.model_source
                } else {
                    &saved.effort_source
                };
                source
                    .strip_prefix("tier:")
                    .or_else(|| source.strip_prefix("tier-pin:"))
            })
        });
        let declared = tier.and_then(|tier| {
            let value = self.framework_tier?.get(self.runtime)?.get(field)?;
            Some((Some(value.as_str()?.into()), format!("tier:{tier}")))
        });
        if let Some(tier) = tier {
            for (path, source) in [
                (
                    format!("hosts.{}.tiers.{tier}.{}.{field}", self.host, self.runtime),
                    format!("tier-pin:{tier}"),
                ),
                (
                    format!("tiers.{tier}.{}.{field}", self.runtime),
                    format!("tier-pin:{tier}"),
                ),
            ] {
                if let Some(value) = lookup(self.config, &path).and_then(Value::as_str) {
                    return (Some(value.into()), source);
                }
            }
        }
        if field != "model"
            && let Some(declared) = declared
        {
            return declared;
        }
        for path in [
            format!(
                "hosts.{}.models.{}.{}.{field}",
                self.host, self.runtime, self.role
            ),
            format!("models.{}.{}.{field}", self.runtime, self.role),
            format!(
                "hosts.{}.models.{}.default.{field}",
                self.host, self.runtime
            ),
            format!("models.{}.default.{field}", self.runtime),
        ] {
            if let Some(value) = lookup(self.config, &path).and_then(Value::as_str) {
                let source = format!(
                    "config:{}",
                    path.strip_suffix(&format!(".{field}")).unwrap_or(&path)
                );
                return (Some(value.into()), source);
            }
        }
        declared.unwrap_or((None, "default".into()))
    }

    fn context(&self) -> Result<(Option<Limit>, Option<String>), ErrorRecord> {
        if let Some(limit) = self.overrides.context {
            return Ok((Some(limit), Some("explicit".into())));
        }
        if let Some(limit) = self.overrides.environment_context {
            return Ok((Some(limit), Some("environment".into())));
        }
        if let Some(saved) = self.saved
            && (!self.moving
                || saved.context_source.as_deref().is_some_and(|source| {
                    source == "explicit"
                        || source == "environment"
                        || source.starts_with("derived:")
                }))
        {
            return Ok((saved.context, saved.context_source.clone()));
        }
        for path in [
            format!("hosts.{}.context.{}.limit", self.host, self.runtime),
            format!("context.{}.limit", self.runtime),
        ] {
            if let Some(value) = lookup(self.config, &path).filter(|value| !value.is_null()) {
                return Ok((
                    Some(Limit::parse_value(value)?),
                    Some(format!("config:{path}")),
                ));
            }
        }
        for path in [
            format!("hosts.{}.context.{}.limit_pct", self.host, self.runtime),
            format!("context.{}.limit_pct", self.runtime),
        ] {
            if let Some(value) = lookup(self.config, &path) {
                if value.is_null() {
                    return Ok((None, None));
                }
                let percent = value
                    .as_f64()
                    .ok_or_else(|| error("invalid_ctx_limit", "invalid configured percentage"))?;
                return Ok((Some(Limit::percent(percent)?), None));
            }
        }
        Ok((
            self.policy
                .default_percent
                .map(Limit::percent)
                .transpose()?,
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_formats_and_ranges() {
        for value in ["350k", "350000"] {
            assert_eq!(Limit::parse(value).ok(), Some(Limit::Tokens(350000)));
        }
        for value in ["70%", "0.7"] {
            assert_eq!(Limit::parse(value).ok(), Some(Limit::Percent(70.0)));
        }
        for value in [
            "NaN%",
            "inf%",
            "0%",
            "96%",
            "49999",
            "-50000",
            "18446744073709551615k",
        ] {
            assert!(Limit::parse(value).is_err(), "{value}");
        }
    }

    #[test]
    fn resolution_precedence_stickiness_and_move() -> Result<(), ErrorRecord> {
        let config = json!({"models":{"synthetic":{"default":{"model":"base"},"lane":{"model":"role"}}},"hosts":{"box-a":{"models":{"synthetic":{"lane":{"model":"host-role"}}}}},"tiers":{"sample":{"synthetic":{"model":"tier"}}}});
        let overrides = Overrides::default();
        let efforts = vec!["low".into(), "high".into()];
        let mut request = Request {
            config: &config,
            host: "box-a",
            runtime: "synthetic",
            role: "lane",
            tier: Some("sample"),
            framework_tier: None,
            overrides: &overrides,
            saved: None,
            moving: false,
            policy: RuntimePolicy {
                efforts: &efforts,
                default_percent: Some(70.0),
                window: Some(1_000_000),
                window_source: "assumed",
                ceiling: None,
                roster: &[],
            },
        };
        let resolved = request.resolve()?;
        assert_eq!(resolved.saved.model.as_deref(), Some("tier"));
        assert_eq!(resolved.context_limit, Some(700000));
        let tier_saved = resolved.saved;
        let destination = json!({"tiers":{"sample":{"synthetic":{"model":"destination-tier"}}}});
        request.tier = None;
        request.saved = Some(&tier_saved);
        request.moving = true;
        request.config = &destination;
        assert_eq!(
            request.resolve()?.saved.model.as_deref(),
            Some("destination-tier")
        );
        request.saved = None;
        request.moving = false;
        request.config = &config;
        let saved = request.resolve()?.saved;
        assert_eq!(saved.model.as_deref(), Some("host-role"));
        request.saved = Some(&saved);
        request.config = &Value::Null;
        assert_eq!(request.resolve()?.saved.model.as_deref(), Some("host-role"));
        request.moving = true;
        assert_eq!(request.resolve()?.saved.model, None);
        request.saved = None;
        let mut next_config = config.clone();
        next_config["hosts"]["box-a"]["models"]["synthetic"]["lane"]["model"] = Value::Null;
        request.config = &next_config;
        assert_eq!(request.resolve()?.saved.model.as_deref(), Some("role"));
        Ok(())
    }

    #[test]
    fn operator_model_pins_win_over_the_framework_tier() -> Result<(), ErrorRecord> {
        let framework = json!({"synthetic":{"model":"moving-alias","effort":"high"}});
        let overrides = Overrides::default();
        let efforts = vec!["low".into(), "high".into()];
        for (config, model, source) in [
            (json!({}), "moving-alias", "tier:sample"),
            (
                json!({"models":{"synthetic":{"default":{"model":"pin","effort":"low"}}}}),
                "pin",
                "config:models.synthetic.default",
            ),
            (
                json!({"tiers":{"sample":{"synthetic":{"model":"tier-pin"}}}}),
                "tier-pin",
                "tier-pin:sample",
            ),
        ] {
            let resolved = Request {
                config: &config,
                host: "box-a",
                runtime: "synthetic",
                role: "lane",
                tier: Some("sample"),
                framework_tier: Some(&framework),
                overrides: &overrides,
                saved: None,
                moving: false,
                policy: RuntimePolicy {
                    efforts: &efforts,
                    default_percent: None,
                    window: None,
                    window_source: "unknown",
                    ceiling: None,
                    roster: &[],
                },
            }
            .resolve()?;
            assert_eq!(resolved.saved.model.as_deref(), Some(model));
            assert_eq!(resolved.saved.model_source, source);
            assert_eq!(resolved.saved.effort.as_deref(), Some("high"));
        }
        Ok(())
    }

    #[test]
    fn explicit_values_unknown_windows_and_invalid_effort() -> Result<(), ErrorRecord> {
        let config = json!({});
        let overrides = Overrides {
            model: Some("unknown".into()),
            context: Some(Limit::Tokens(100000)),
            ..Overrides::default()
        };
        let efforts = vec!["high".into()];
        let mut request = Request {
            config: &config,
            host: "box-a",
            runtime: "synthetic",
            role: "lane",
            tier: None,
            framework_tier: None,
            overrides: &overrides,
            saved: None,
            moving: false,
            policy: RuntimePolicy {
                efforts: &efforts,
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: &[],
            },
        };
        assert_eq!(request.resolve()?.warnings.len(), 2);
        let percentage = Overrides {
            context: Some(Limit::Percent(70.0)),
            ..overrides.clone()
        };
        request.overrides = &percentage;
        assert_eq!(
            request.resolve().err().map(|e| e.code),
            Some("invalid_ctx_limit".into())
        );
        let invalid = Overrides {
            effort: Some("invalid".into()),
            ..percentage.clone()
        };
        request.overrides = &invalid;
        assert_eq!(
            request.resolve().err().map(|e| e.code),
            Some("invalid_effort".into())
        );
        Ok(())
    }
}
