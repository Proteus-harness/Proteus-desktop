//! Decode a command envelope once, using the same DTO as the server.
use proteus_contracts::app_protocol::StdioOutput;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn command_output<T: DeserializeOwned>(response: StdioOutput) -> Result<T, String> {
    let output = required_command_value(response)?;
    serde_json::from_value(output).map_err(|error| format!("invalid command output: {error}"))
}

/// Take an already decoded payload without rebuilding it through Deserialize.
pub fn required_command_value(response: StdioOutput) -> Result<Value, String> {
    command_value(response)?.ok_or_else(|| "command succeeded without output".into())
}

pub fn command_value(response: StdioOutput) -> Result<Option<Value>, String> {
    match response {
        StdioOutput::Response {
            ok: true, output, ..
        } => Ok(output),
        StdioOutput::Response { error, .. } => {
            Err(error.unwrap_or_else(|| "command failed without an error".into()))
        }
        StdioOutput::Event { .. } => Err("unexpected event instead of command response".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledgement_accepts_an_empty_successful_response() {
        let response = StdioOutput::Response {
            id: None,
            ok: true,
            output: None,
            error: None,
        };
        assert_eq!(command_value(response.clone()), Ok(None));
        let error = "command succeeded without output".to_owned();
        assert_eq!(
            command_output::<Value>(response.clone()),
            Err(error.clone())
        );
        assert_eq!(required_command_value(response), Err(error));
    }
}
