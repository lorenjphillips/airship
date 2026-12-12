use super::*;

pub enum BaseUrlBinding {
    Env(&'static str),
    Argv(fn(&Provider) -> String),
}

pub struct EndpointSpec {
    pub wire_api: &'static str,
    pub base_url: BaseUrlBinding,
    pub key_env: &'static str,
    pub blank_env: &'static [&'static str],
    pub headers_env: Option<&'static str>,
    pub models_path: &'static str,
}

impl EndpointSpec {
    pub fn environment(&self, provider: &Provider) -> BTreeMap<String, String> {
        let mut env = self
            .blank_env
            .iter()
            .map(|name| ((*name).into(), String::new()))
            .collect::<BTreeMap<_, _>>();
        if let BaseUrlBinding::Env(name) = self.base_url {
            env.insert(name.into(), provider.base_url.clone());
        }
        if let Some(name) = self.headers_env {
            env.insert(
                name.into(),
                provider
                    .headers
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        env
    }

    pub fn matches(&self, provider: &Provider, binding: &Binding) -> bool {
        match self.base_url {
            BaseUrlBinding::Env(name) => binding.env.get(name) == Some(&provider.base_url),
            BaseUrlBinding::Argv(argument) => binding
                .argv
                .windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == argument(provider)),
        }
    }
}

pub fn require_support(
    adapter: super::super::ReadAdapter,
    wire_api: &str,
) -> Result<(), ErrorRecord> {
    if supports(adapter, wire_api) {
        Ok(())
    } else {
        Err(error(
            "provider_unsupported",
            format!(
                "runtime requires wire_api={}; use a compatible gateway such as LiteLLM/OpenRouter",
                adapter.endpoint_spec().wire_api
            ),
        ))
    }
}

pub(super) fn for_wire(wire_api: &str) -> Option<&'static EndpointSpec> {
    [
        super::super::ReadAdapter::Codex,
        super::super::ReadAdapter::Claude,
    ]
    .into_iter()
    .map(|adapter| adapter.endpoint_spec())
    .find(|spec| spec.wire_api == wire_api)
}
