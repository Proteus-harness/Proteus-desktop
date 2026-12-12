mod reports;

use anyhow::{Result, bail, ensure};
use proteus_contracts::{
    app_protocol::execution::{ExecutionResult, SubmitAggregateExecution},
    domain::ExecutionId,
};

use super::Api;

impl Api {
    pub(crate) fn submit_aggregate(
        &self,
        request: &SubmitAggregateExecution,
    ) -> Result<ExecutionResult> {
        let response = self
            .agent
            .post(format!("{}/executions/aggregate", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(request)?;
        let status = response.status();
        let mut body = response.into_body();
        if !status.is_success() {
            let message = body.into_with_config().read_to_string()?;
            bail!("POST /executions/aggregate: {status}: {message}");
        }
        Ok(body.read_json()?)
    }

    pub(crate) fn execution_result(&self, id: ExecutionId) -> Result<ExecutionResult> {
        let result = self.get(&format!("/executions/{id}"), None)?;
        let (ExecutionResult::Pending { execution_id }
        | ExecutionResult::Completed { execution_id, .. }) = result;
        ensure!(
            id == execution_id,
            "Core вернул результат другого выполнения"
        );
        Ok(result)
    }
}
