use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use serde_json::Value;

use khitmee_proto::EngineError;

const QUERY_REPORT_SPOOL_PREFIX: &[u8] = br#"{"_link_titles":{},"message":{"result":["#;

pub struct QueryReportJsonSpoolWriter {
    writer: BufWriter<File>,
    path: PathBuf,
    first_row: bool,
    rows_written: usize,
    finished: bool,
}

impl QueryReportJsonSpoolWriter {
    pub fn create(tag: &str) -> Result<Self, EngineError> {
        let nonce = rand::random::<u64>();
        let path = std::env::temp_dir().join(format!(
            "khitmee-{tag}-{}-{nonce:016x}.json",
            std::process::id()
        ));
        Self::create_at_path(path)
    }

    pub fn create_at_path(path: PathBuf) -> Result<Self, EngineError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(&path)
            .map_err(|e| EngineError::Internal(format!("open query-report spool failed: {e}")))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer
            .write_all(QUERY_REPORT_SPOOL_PREFIX)
            .map_err(|e| EngineError::Internal(format!("query-report spool write failed: {e}")))?;
        Ok(Self {
            writer,
            path,
            first_row: true,
            rows_written: 0,
            finished: false,
        })
    }

    pub fn write_result_row(&mut self, row: &Value) -> Result<(), EngineError> {
        if !self.first_row {
            self.writer.write_all(b",").map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
        }
        serde_json::to_writer(&mut self.writer, row).map_err(|e| {
            EngineError::Internal(format!("query-report row serialization failed: {e}"))
        })?;
        self.first_row = false;
        self.rows_written += 1;
        Ok(())
    }

    pub fn rows_written(&self) -> usize {
        self.rows_written
    }

    pub fn finish(
        mut self,
        columns: &[Value],
        execution_time: f64,
        add_total_row: i32,
    ) -> Result<PathBuf, EngineError> {
        let path = self.path.clone();
        let result: Result<(), EngineError> = (|| {
            self.writer.write_all(b"],\"columns\":").map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
            serde_json::to_writer(&mut self.writer, columns).map_err(|e| {
                EngineError::Internal(format!("query-report column serialization failed: {e}"))
            })?;
            self.writer.write_all(
                b",\"message\":null,\"chart\":null,\"report_summary\":null,\"skip_total_row\":0,\"status\":null,\"execution_time\":",
            ).map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
            serde_json::to_writer(&mut self.writer, &execution_time).map_err(|e| {
                EngineError::Internal(format!("query-report timing serialization failed: {e}"))
            })?;
            let total_row_json = if add_total_row == 0 { "0" } else { "true" };
            let tail = [",\"", "add_total_row", "\":", total_row_json, "}}"].concat();
            self.writer.write_all(tail.as_bytes()).map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
            self.writer.flush().map_err(|e| {
                EngineError::Internal(format!("query-report spool flush failed: {e}"))
            })?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.finished = true;
                Ok(path)
            }
            Err(error) => Err(error),
        }
    }
}

impl Drop for QueryReportJsonSpoolWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_proto::wire::QueryReportResponse;
    use serde_json::json;

    fn reference_envelope_bytes(
        rows: Vec<Value>,
        columns: Vec<Value>,
        execution_time: f64,
        add_total_row: i32,
    ) -> Vec<u8> {
        let response = QueryReportResponse {
            result: rows,
            columns,
            message: None,
            chart: None,
            report_summary: None,
            skip_total_row: Value::from(0),
            status: None,
            execution_time,
            add_total_row,
        };
        let mut envelope = serde_json::Map::new();
        envelope.insert("_link_titles".to_string(), Value::Object(serde_json::Map::new()));
        envelope.insert(
            "message".to_string(),
            serde_json::to_value(&response).unwrap(),
        );
        serde_json::to_vec(&Value::Object(envelope)).unwrap()
    }

    fn spool_bytes(
        rows: &[Value],
        columns: &[Value],
        execution_time: f64,
        add_total_row: i32,
    ) -> Vec<u8> {
        let path = std::env::temp_dir().join(format!(
            "khitmee-spool-test-{}-{:016x}.json",
            std::process::id(),
            rand::random::<u64>()
        ));
        let mut writer = QueryReportJsonSpoolWriter::create_at_path(path.clone()).unwrap();
        for row in rows {
            writer.write_result_row(row).unwrap();
        }
        let finished = writer.finish(columns, execution_time, add_total_row).unwrap();
        assert_eq!(finished, path);
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        bytes
    }

    #[test]
    fn spool_output_is_byte_identical_to_envelope() {
        let columns = vec![
            json!({"label": "Item", "fieldname": "item_code", "fieldtype": "Link", "options": "Item", "width": 100}),
            json!({"label": "Balance Qty", "fieldname": "bal_qty", "fieldtype": "Float", "width": 100}),
        ];
        let rows = vec![
            json!({"item_code": "ITEM-1", "bal_qty": 3.5}),
            json!({"item_code": "ITEM-2", "bal_qty": 0.0}),
            json!(["Total", 3.5]),
        ];
        for add_total_row in [0, 1] {
            let expected = reference_envelope_bytes(rows.clone(), columns.clone(), 1.25, add_total_row);
            let actual = spool_bytes(&rows, &columns, 1.25, add_total_row);
            assert_eq!(
                actual,
                expected,
                "spool bytes differ from envelope bytes (add_total_row={add_total_row})"
            );
        }
    }

    #[test]
    fn unfinished_spool_file_is_removed_on_drop() {
        let path = std::env::temp_dir().join(format!(
            "khitmee-spool-drop-test-{}-{:016x}.json",
            std::process::id(),
            rand::random::<u64>()
        ));
        {
            let _writer = QueryReportJsonSpoolWriter::create_at_path(path.clone()).unwrap();
        }
        assert!(!path.exists(), "unfinished spool file was not cleaned up");
    }
}
