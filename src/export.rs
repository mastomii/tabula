//! CSV files only become visible at their destination after every row is written.
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

use crate::driver::{Backend, PageQuery, ResultSet};
use crate::{grid, workspace, App, Dialog};

#[derive(Default)]
struct State {
    rows: AtomicUsize,
    canceled: AtomicBool,
}

pub struct Progress {
    state: Arc<State>,
    result: mpsc::Receiver<Result<String, String>>,
}

impl Progress {
    pub fn cancel(&self) {
        self.state.canceled.store(true, Relaxed);
    }
}

struct Output {
    path: PathBuf,
    state: Arc<State>,
    done: mpsc::Sender<Result<String, String>>,
}

impl Output {
    fn new(path: PathBuf) -> (Self, Progress) {
        let (done, result) = mpsc::channel();
        let state = Arc::new(State::default());
        (Self { path, state: state.clone(), done }, Progress { state, result })
    }

    fn check(&self) -> io::Result<()> {
        if self.state.canceled.load(Relaxed) {
            return Err(io::Error::other("Canceled"));
        }
        Ok(())
    }

    fn write(&self, file: &mut impl Write, rows: &ResultSet) -> io::Result<()> {
        grid::write_csv(file, rows, self.state.rows.load(Relaxed) == 0, || {
            self.check()?;
            self.state.rows.fetch_add(1, Relaxed);
            Ok(())
        })
    }

    fn finish(&self, write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>) {
        let result = self.save(write);
        let message = match result {
            Ok(()) => Ok(format!("Exported {} rows to {}", self.state.rows.load(Relaxed), self.path.display())),
            Err(_) if self.state.canceled.load(Relaxed) => Ok("Export canceled".into()),
            Err(e) => Err(e.to_string()),
        };
        let _ = self.done.send(message);
    }

    fn save(&self, write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>) -> io::Result<()> {
        self.check()?;
        let nonce = getrandom::u64().map_err(|e| io::Error::other(e.to_string()))?;
        let temp = self.path.with_file_name(format!(".tabula-{nonce:016x}.part"));
        let file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        let result = (|| {
            let mut writer = BufWriter::new(file);
            write(&mut writer)?;
            writer.flush()?;
            writer.get_ref().sync_all()?;
            drop(writer);
            self.check()?;
            fs::rename(&temp, &self.path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

/// Use the existing database worker so in-memory databases and session settings
/// are preserved, and statements from this session cannot interleave with pages.
pub struct TableExport {
    output: Output,
    query: PageQuery,
    keys: Vec<(String, bool)>,
    columns: Vec<String>,
}

impl TableExport {
    pub fn run(self, backend: &mut Backend) {
        let Self { output, mut query, keys, columns } = self;
        output.finish(|file| {
            query.offset = 0;
            loop {
                output.check()?;
                let (sql, _) = backend.driver.page_sql_with_keys(&query, &keys);
                let batch = backend.run(&sql).map_err(io::Error::other)?;
                if batch.more.is_some() || batch.columns != columns {
                    return Err(io::Error::other("Incomplete result or changed columns. Reload the table and retry."));
                }
                output.write(file, &batch)?;
                if batch.rows.len() < query.limit {
                    return Ok(());
                }
                query.offset += batch.rows.len();
            }
        });
    }
}

impl App {
    fn csv_output(&mut self, name: &str, partial: bool) -> Option<Output> {
        if self.export_job.is_some() {
            self.status = "An export is already in progress".into();
            return None;
        }
        let name = name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        let title = if partial { "Export partial result as CSV" } else { "Export CSV" };
        let path = rfd::FileDialog::new()
            .set_title(title)
            .set_file_name(format!("{name}.csv"))
            .add_filter("CSV", &["csv"])
            .save_file()?;
        if path.canonicalize().is_ok_and(|target| {
            self.workspaces
                .iter()
                .any(|ws| !ws.cfg.path.is_empty() && Path::new(&ws.cfg.path).canonicalize().is_ok_and(|p| p == target))
        }) {
            self.dialog =
                Some(Dialog::Message("Export failed".into(), "Choose a different file from the open database.".into()));
            return None;
        }
        let (output, progress) = Output::new(path);
        self.export_job = Some(progress);
        Some(output)
    }

    pub fn export_result(&mut self, rows: Arc<ResultSet>, name: String) {
        if let Some(output) = self.csv_output(&name, rows.more.is_some()) {
            std::thread::spawn(move || output.finish(|file| output.write(file, &rows)));
        }
    }

    pub fn export_all(&mut self, id: u64) {
        let Some(ws) = self.ws() else { return };
        let Some(tab) = ws.tab(id) else { return };
        if !ws.driver().filterable() || tab.loading || tab.error.is_some() || tab.has_edits() {
            return;
        }
        let Some(query) = workspace::page_query(tab, 1000) else { return };
        let Some(page) = &tab.page else { return };
        let Some(info) = &tab.info else { return };
        if !info.columns.iter().any(|c| c.pk) {
            return;
        }
        let keys = tab.page_keys();
        let columns = page.columns.clone();
        let name = tab.title.clone();
        if let Some(output) = self.csv_output(&name, false) {
            if let Some(ws) = self.ws_mut() {
                ws.export_table(TableExport { output, query, keys, columns });
            }
        }
    }

    pub fn export_progress(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.export_job else { return };
        if self.dialog.is_some() || self.finder.is_some() {
            return;
        }
        let result = match job.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                egui::Window::new("Export CSV").collapsible(false).resizable(false).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("{} rows", job.state.rows.load(Relaxed)));
                        if job.state.canceled.load(Relaxed) {
                            ui.label("Canceling…");
                        } else if ui.button("Cancel").clicked() {
                            job.cancel();
                        }
                    });
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err("The export worker stopped.".into()),
        };
        match result {
            Ok(status) => self.status = status,
            Err(error) => self.dialog = Some(Dialog::Message("Export failed".into(), error)),
        }
        self.export_job = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ConnConfig, Driver};

    #[test]
    fn filtered_sqlite_export_starts_at_zero_and_orders_ties_across_batches() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut backend = Backend::connect(&cfg).unwrap();
        backend.run("CREATE TABLE t(k TEXT PRIMARY KEY, score INTEGER)").unwrap();
        backend.run("INSERT INTO t VALUES ('c', 2), ('b', 2), ('a', 2), ('x', 0), ('z', 4)").unwrap();
        let query = PageQuery {
            table: "t".into(),
            schema: "main".into(),
            order: Some(("score".into(), false)),
            filter: Some("score > 0".into()),
            limit: 2,
            offset: 2,
        };
        let path = std::env::temp_dir().join(format!("tabula-export-{}.csv", getrandom::u64().unwrap()));
        let (output, progress) = Output::new(path.clone());
        TableExport { output, query, keys: vec![("k".into(), true)], columns: vec!["k".into(), "score".into()] }
            .run(&mut backend);
        progress.result.recv().unwrap().unwrap();
        assert_eq!(progress.state.rows.load(Relaxed), 4);
        assert_eq!(fs::read_to_string(&path).unwrap(), "k,score\r\nz,4\r\na,2\r\nb,2\r\nc,2\r\n");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn canceled_and_failed_writes_leave_destination_unchanged() {
        let dir = std::env::temp_dir().join(format!("tabula-export-{}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("existing.csv");
        fs::write(&path, "original").unwrap();
        for cancel in [true, false] {
            let (output, progress) = Output::new(path.clone());
            output.finish(|file| {
                file.write_all(b"partial")?;
                if cancel {
                    progress.cancel();
                    Ok(())
                } else {
                    Err(io::Error::other("test failure"))
                }
            });
            assert_eq!(progress.result.recv().unwrap().is_ok(), cancel);
            assert_eq!(fs::read_to_string(&path).unwrap(), "original");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
