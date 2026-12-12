//! Rows are provisional. Only an ordered, complete report with a matching
//! checksum can replace a saved result in the window group.
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use proteus_contracts::app_protocol::execution::{
    CreateExecutionReport, ExecutionReport, ExecutionReportFailure, ExecutionReportRow,
    ExecutionReportUpdate, MAX_REPORT_ROWS, report_checksum_input,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::Api;

const MAX_STREAM_BYTES: u64 = 64 * 1024;

impl Api {
    pub(crate) fn create_execution_report(
        &self,
        request: &CreateExecutionReport,
        preview: impl FnMut(ExecutionReportRow) -> Result<()>,
    ) -> Result<ExecutionReport> {
        let response = self
            .agent
            .post(format!("{}/executions/reports", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .timeout_global(Some(Duration::from_secs(90)))
            .build()
            .send_json(request)?;
        match response.status().as_u16() {
            200 => {}
            404 => bail!("Одно из выполнений не найдено"),
            409 => bail!("Результат ещё не готов или ID отчёта уже занят"),
            503 => bail!("Хранилище отчётов недоступно"),
            status => bail!("Не удалось создать отчёт (HTTP {status})"),
        }
        read_stream(response.into_body().into_reader(), request, preview)
    }

    pub(crate) fn execution_report(&self, id: Uuid) -> Result<ExecutionReport> {
        let response = self
            .agent
            .get(format!("{}/executions/reports/{id}", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .call()?;
        match response.status().as_u16() {
            200 => {}
            404 => bail!("Отчёт не найден в этом профиле"),
            status => bail!("Не удалось открыть отчёт (HTTP {status})"),
        }
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MAX_STREAM_BYTES)
            .read_to_vec()?;
        verify(serde_json::from_slice(&bytes)?, id)
    }
}

fn verify(report: ExecutionReport, id: Uuid) -> Result<ExecutionReport> {
    ensure!(
        report.report_id == id && !id.is_nil(),
        "Получен другой отчёт"
    );
    ensure!(
        (1..=MAX_REPORT_ROWS).contains(&report.rows.len()),
        "Некорректный размер отчёта"
    );
    let mut ids = HashSet::new();
    ensure!(
        report.rows.iter().all(|row| ids.insert(row.execution_id)),
        "В отчёте повторяется выполнение"
    );
    let body = serde_json::to_vec(&report_checksum_input(id, &report.rows))?;
    let digest = format!("{:x}", Sha256::digest(body));
    ensure!(
        digest == report.sha256,
        "Контрольная сумма отчёта не совпала"
    );
    Ok(report)
}

fn read_stream(
    reader: impl Read,
    request: &CreateExecutionReport,
    mut preview: impl FnMut(ExecutionReportRow) -> Result<()>,
) -> Result<ExecutionReport> {
    let mut input = BufReader::new(reader.take(MAX_STREAM_BYTES + 1));
    let mut rows = Vec::new();
    let mut line = Vec::new();
    let mut bytes = 0;
    let mut terminal = None;
    loop {
        line.clear();
        let size = input.read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        bytes += size as u64;
        ensure!(bytes <= MAX_STREAM_BYTES, "Превышен размер отчёта");
        ensure!(
            terminal.is_none() && line.ends_with(b"\n"),
            "Нарушена разметка потока отчёта"
        );
        match serde_json::from_slice::<ExecutionReportUpdate>(&line)? {
            ExecutionReportUpdate::Row { row } => {
                ensure!(
                    rows.len() < MAX_REPORT_ROWS
                        && request.execution_ids.get(rows.len()) == Some(&row.execution_id),
                    "Набор или порядок строк изменился"
                );
                preview(row.clone())?;
                rows.push(row);
            }
            ExecutionReportUpdate::Failed { code } => match code {
                ExecutionReportFailure::NotFound => bail!("Выполнение не найдено"),
                ExecutionReportFailure::Pending => bail!("Дождитесь завершения всех выполнений"),
                ExecutionReportFailure::Conflict => bail!("У отчёта с этим ID другой состав"),
                ExecutionReportFailure::Unavailable => {
                    bail!("Не удалось прочитать или сохранить отчёт")
                }
            },
            ExecutionReportUpdate::Completed {
                report_id,
                count,
                sha256,
            } => {
                ensure!(
                    rows.len() == count as usize && rows.len() == request.execution_ids.len(),
                    "Получены не все строки отчёта"
                );
                terminal = Some((report_id, sha256));
            }
        }
    }
    let (report_id, sha256) = terminal.context("Поток оборвался до подтверждения отчёта")?;
    verify(
        ExecutionReport {
            report_id,
            rows,
            sha256,
        },
        request.report_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::{domain::ExecutionId, record_store::AggregateResult};

    #[test]
    fn report_stream_requires_its_complete_ordered_and_verified_terminal_frame() {
        let id = Uuid::from_u128(500);
        let execution_ids = (1..=2)
            .map(|n| ExecutionId::from_uuid(Uuid::from_u128(n)))
            .collect();
        let request = CreateExecutionReport {
            report_id: id,
            execution_ids,
        };
        let rows = request
            .execution_ids
            .iter()
            .map(|&execution_id| ExecutionReportRow {
                execution_id,
                result: AggregateResult {
                    count: 1,
                    sum: 7,
                    min: 7,
                    max: 7,
                },
            })
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&report_checksum_input(id, &rows)).unwrap();
        let digest = format!("{:x}", Sha256::digest(bytes));
        let frame = |value| format!("{}\n", serde_json::to_string(&value).unwrap());
        let a = frame(ExecutionReportUpdate::Row {
            row: rows[0].clone(),
        });
        let b = frame(ExecutionReportUpdate::Row {
            row: rows[1].clone(),
        });
        let end = frame(ExecutionReportUpdate::Completed {
            report_id: id,
            count: 2,
            sha256: digest.clone(),
        });
        let good = format!("{a}{b}{end}");
        let mut seen = vec![];
        let report = read_stream(good.as_bytes(), &request, |row| {
            seen.push(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, rows);
        assert_eq!(report.rows, rows);
        for invalid in [
            format!("{b}{a}{end}"),
            format!("{a}{a}{end}"),
            format!("{a}{end}"),
            format!("{a}{b}"),
            format!("{good}{end}"),
            good.replace(&digest, "wrong"),
            good.replace(&id.to_string(), &Uuid::from_u128(600).to_string()),
            format!(
                "{a}{}",
                frame(ExecutionReportUpdate::Failed {
                    code: ExecutionReportFailure::Pending
                })
            ),
            format!("{}{good}", " ".repeat(MAX_STREAM_BYTES as usize)),
        ] {
            assert!(read_stream(invalid.as_bytes(), &request, |_| Ok(())).is_err());
        }
        let mut previews = 0;
        assert!(
            read_stream(good.as_bytes(), &request, |_| {
                previews += 1;
                bail!("closed")
            })
            .is_err()
        );
        assert_eq!(previews, 1);
    }
}
