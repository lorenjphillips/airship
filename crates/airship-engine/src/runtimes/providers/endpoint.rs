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
    provider: &Provider,
) -> Result<(), ErrorRecord> {
    let endpoint = adapter.endpoint_spec().ok_or_else(|| {
        error(
            "provider_unsupported",
            "runtime has no provider adapter; select a supported runtime",
        )
    })?;
    if endpoint.wire_api == provider.wire_api {
        provider.validate_endpoint()
    } else {
        Err(error(
            "provider_unsupported",
            format!(
                "runtime requires wire_api={}; use a compatible gateway such as LiteLLM/OpenRouter",
                endpoint.wire_api
            ),
        ))
    }
}

impl Provider {
    pub fn validate_endpoint(&self) -> Result<(), ErrorRecord> {
        Endpoint::parse(&self.base_url).map(|_| ()).map_err(|()| {
            error(
                "provider_unsupported",
                "provider endpoint requires HTTPS or loopback HTTP; use an HTTPS gateway or a localhost/loopback proxy",
            )
        })
    }
}

pub(super) fn for_wire(wire_api: &str) -> Option<&'static EndpointSpec> {
    super::super::ReadAdapter::ALL
        .into_iter()
        .filter_map(super::super::ReadAdapter::endpoint_spec)
        .find(|spec| spec.wire_api == wire_api)
}
