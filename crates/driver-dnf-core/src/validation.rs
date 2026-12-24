use driver_api::{ApiVersion, DriverError, DriverResult};
use serde_json::Value;

pub(crate) const API: ApiVersion = ApiVersion { major: 1, minor: 2 };

pub(crate) fn check_api(api: ApiVersion) -> DriverResult<()> {
    if api == API {
        Ok(())
    } else {
        Err(DriverError::new(
            "INCOMPATIBLE_API",
            "Module contracts require Agent API 1.2",
        ))
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> DriverError {
    DriverError::new("INVALID_PARAMS", message)
}

pub(crate) fn request<'a>(
    value: &'a Value,
    key: &str,
) -> DriverResult<(&'a str, &'a str, &'a Value)> {
    let (Some(name), Some(version), Some(args)) = (
        value[key].as_str(),
        value["contractVersion"].as_str(),
        value.get("args"),
    ) else {
        return Err(invalid("Expected contract key, contractVersion and args"));
    };
    if value.as_object().is_none_or(|obj| obj.len() != 3) || !args.is_object() {
        return Err(invalid("Unexpected envelope field or invalid args"));
    }
    Ok((name, version, args))
}

pub(crate) fn parameters(spec: &Value, args: &Value) -> DriverResult<()> {
    use driver_contract::Invalid;
    driver_contract::scope::check(spec, args).map_err(|code| {
        DriverError::new(code, "No usable implementation for the requested scope")
    })?;
    driver_contract::validate(spec, args).map_err(|err| match err {
        Invalid::Schema => DriverError::new("incompatible_contract", "Invalid parameter schema"),
        Invalid::Missing(name) => invalid(format!("Missing required argument {name}")),
        Invalid::Argument(name) => invalid(format!("Unknown or invalid argument {name}")),
        Invalid::Limit(name) => {
            DriverError::new("missing_option", format!("Unsupported option for {name}"))
        }
    })
}

pub(crate) fn sample_shape(spec: &Value, result: &Value) -> DriverResult<()> {
    if driver_contract::valid_sample(spec, result) {
        Ok(())
    } else {
        Err(DriverError::new(
            "INVALID_RESULT",
            "The reader returned a malformed business sample",
        ))
    }
}
