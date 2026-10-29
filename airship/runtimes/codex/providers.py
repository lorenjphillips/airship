"""Codex custom model provider config overrides; contains no credential values."""
import json
from ... import errors


def overrides(provider):
    if provider["wire_api"] != "responses":
        raise errors.refused("Codex custom providers require the Responses API", "provider_unsupported",
                             hint="configure a gateway exposing /responses")
    name = "airship_" + provider["id"].replace("-", "_")
    prefix = "model_providers." + name + "."
    values = {"model_provider": name, prefix + "name": provider["name"],
              prefix + "base_url": provider["base_url"], prefix + "env_key": "AIRSHIP_PROVIDER_KEY",
              prefix + "wire_api": provider["wire_api"], prefix + "requires_openai_auth": False}
    for key, value in provider.get("headers", {}).items():
        values[prefix + "http_headers." + json.dumps(key)] = value
    return [item for key, value in values.items() for item in ("-c", key + "=" + json.dumps(value, ensure_ascii=False))]
