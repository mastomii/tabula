// One open connection: its worker session, the table list, its tabs, and the bookkeeping
// that routes worker replies back to the tab that asked.

use std::collections::{HashMap, HashSet};

use crate::db::Cell;
use crate::driver::{
    first_keyword, ConnConfig, Driver, Job, Outcome, PageQuery, RelKind, ResultSet, ScriptControl, Session, TableInfo,
    TableRef,
};
use crate::grid::{Edits, GridState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Data,
    Structure,
}

#[derive(Clone, PartialEq)]
pub enum TabKind {
    Table { schema: String, name: String, rel: RelKind },
    Query,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FilterOp {
    Contains,
    Equals,
    NotEquals,
    Greater,
    Less,
    Like,
    IsNull,
    NotNull,
}

impl FilterOp {
    pub const ALL: [FilterOp; 8] = [
        FilterOp::Contains,
        FilterOp::Equals,
        FilterOp::NotEquals,
        FilterOp::Greater,
        FilterOp::Less,
        FilterOp::Like,
        FilterOp::IsNull,
        FilterOp::NotNull,
    ];
    pub fn label(self) -> &'static str {
        match self {
            FilterOp::Contains => "contains",
            FilterOp::Equals => "=",
            FilterOp::NotEquals => "≠",
            FilterOp::Greater => ">",
            FilterOp::Less => "<",
            FilterOp::Like => "LIKE",
            FilterOp::IsNull => "IS NULL",
            FilterOp::NotNull => "IS NOT NULL",
        }
    }
    pub fn available_for(self, column: usize) -> bool {
        column != 0 || !matches!(self, Self::Greater | Self::Less)
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, FilterOp::IsNull | FilterOp::NotNull)
    }
}

pub struct Filter {
    /// 0 = any column, otherwise column index + 1.
    pub column: usize,
    pub op: FilterOp,
    pub value: String,
}

impl Default for Filter {
    fn default() -> Self {
        Filter { column: 0, op: FilterOp::Contains, value: String::new() }
    }
}

pub struct Tab {
    pub id: u64,
    pub title: String,
    pub kind: TabKind,
    pub view: View,
    // table tabs
    pub info: Option<TableInfo>,
    // Keep the exact target across metadata retries until the filter can be applied.
    pending_reference: Option<(String, Cell)>,
    pub page: Option<ResultSet>,
    pub total: Option<u64>,
    pub count_rows: bool,
    pub offset: usize,
    pub page_size: usize,
    pub sort: Vec<(String, bool)>,
    pub filters: Vec<Filter>,
    pub filter_any: bool,
    /// Paging and export use the last applied clause, independent of edits to the filter bar.
    pub applied_filter: Option<String>,
    pub edits: Edits,
    pub grid: GridState,
    pub loading: bool,
    pub navigation_blocked: bool,
    pub error: Option<String>,
    // query tabs
    pub sql: String,
    pub sql_file: Option<crate::sqlfile::SqlFile>,
    pub cursor: (usize, usize),
    pub wrap_lines: bool,
    pub results: Vec<std::sync::Arc<ResultSet>>,
    pub shown: usize,
    pub messages: Vec<(bool, String)>,
    pub script: Option<ScriptControl>,
    pub show_messages: bool,
    pub result_grid: GridState,
    pub result_sort: Option<(usize, bool)>,
}

impl Tab {
    fn append_more(&mut self, index: usize, next: ResultSet) {
        let Some(rs) = self.results.get_mut(index) else { return };
        let rs = std::sync::Arc::make_mut(rs);
        // DynamoDB can introduce attributes in later pages. Earlier columns retain their order.
        if next.columns.len() > rs.columns.len() {
            for row in &mut rs.rows {
                row.resize(next.columns.len(), Cell::Null);
            }
            rs.columns = next.columns;
        }
        rs.rows.extend(next.rows);
        rs.more = next.more;
        rs.elapsed_ms += next.elapsed_ms;
        if self.shown == index {
            if let Some((column, asc)) = self.result_sort {
                crate::views::sort_rows(&mut rs.rows, column, asc);
                self.result_grid.sel = None;
            }
        }
        self.messages.push((true, format!("Result {} — {}", index + 1, rs.row_label())));
    }

    fn new(id: u64, title: String, kind: TabKind) -> Tab {
        Tab {
            id,
            title,
            kind,
            view: View::Data,
            info: None,
            pending_reference: None,
            page: None,
            total: None,
            count_rows: true,
            offset: 0,
            page_size: 0,
            sort: Vec::new(),
            filters: vec![Filter::default()],
            filter_any: false,
            applied_filter: None,
            edits: Edits::default(),
            grid: GridState::default(),
            loading: false,
            navigation_blocked: false,
            error: None,
            sql: String::new(),
            sql_file: None,
            cursor: (0, 0),
            wrap_lines: false,
            results: Vec::new(),
            shown: 0,
            messages: Vec::new(),
            script: None,
            show_messages: false,
            result_grid: GridState::default(),
            result_sort: None,
        }
    }

    pub fn is_query(&self) -> bool {
        self.kind == TabKind::Query
    }

    pub fn has_edits(&self) -> bool {
        self.grid.editing.is_some() || !self.edits.is_empty()
    }

    /// The leading sort is already part of PageQuery for native engines.
    /// Both SQL browsing and export use the same tie breakers across page boundaries.
    pub fn page_keys(&self) -> Vec<(String, bool)> {
        let mut keys: Vec<_> = self.sort.iter().skip(1).cloned().collect();
        if let Some(info) = &self.info {
            for pk in info.pk_columns() {
                if !self.sort.iter().any(|(name, _)| *name == pk) {
                    keys.push((pk, true));
                }
            }
        }
        keys
    }

    /// A grid commit keeps its edits until the worker replies. An ordinary
    /// page read can be abandoned, but a script or a commit may still write.
    pub fn write_in_flight(&self) -> bool {
        self.script.is_some() || (self.loading && self.has_edits())
    }

    pub fn table(&self) -> Option<(&str, &str, RelKind)> {
        match &self.kind {
            TabKind::Table { schema, name, rel } => Some((schema, name, *rel)),
            TabKind::Query => None,
        }
    }
}

pub enum ConnState {
    Connecting,
    Ready,
    Failed(String),
}

enum Target {
    Connect,
    Tables,
    Info(u64),
    Page { id: u64, started: std::time::Instant, retry: bool },
    Script(u64),
    More(u64, usize),
    Apply(u64),
}

pub struct Workspace {
    pub cfg: ConnConfig,
    session: Session,
    pub state: ConnState,
    pub version: String,
    pub tables: Vec<TableRef>,
    pub tables_loading: bool,
    pub tables_error: Option<String>,
    pub collapsed: HashSet<String>,
    pub filter: String,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pending: HashMap<u64, Target>,
    pub page_size: usize,
    pub last_status: Option<String>,
}

// egui caches editor undo stacks and grid state by tab ID across all connections.
fn next_tab_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Workspace {
    pub fn open(mut cfg: ConnConfig, ctx: &egui::Context, page_size: usize) -> Workspace {
        cfg.history = None;
        let session = Session::start(cfg.clone(), ctx.clone());
        let mut ws = Workspace {
            cfg,
            session,
            state: ConnState::Connecting,
            version: String::new(),
            tables: Vec::new(),
            tables_loading: true,
            tables_error: None,
            collapsed: HashSet::new(),
            filter: String::new(),
            tabs: Vec::new(),
            active: 0,
            pending: HashMap::new(),
            page_size,
            last_status: None,
        };
        ws.submit(Job::Connect, Target::Connect);
        ws
    }

    pub fn driver(&self) -> Driver {
        self.cfg.driver
    }

    pub fn busy(&self) -> bool {
        self.session.in_flight > 0
    }

    pub fn export_table(&mut self, request: crate::export::TableExport) {
        // Completion and progress go directly to the app even if this tab closes.
        self.session.send(Job::Export(Box::new(request)));
    }

    fn submit(&mut self, job: Job, target: Target) {
        let t = self.session.send(job);
        self.pending.insert(t, target);
    }

    pub fn reconnect(&mut self, ctx: &egui::Context) {
        self.session = Session::start(self.cfg.clone(), ctx.clone());
        self.pending.clear();
        self.state = ConnState::Connecting;
        self.tables_loading = true;
        self.tables_error = None;
        self.submit(Job::Connect, Target::Connect);
        for t in &mut self.tabs {
            t.loading = false;
            t.script = None;
        }
    }

    pub fn refresh_tables(&mut self) {
        if !matches!(self.state, ConnState::Ready) {
            return;
        }
        self.tables_loading = true;
        self.tables_error = None;
        self.submit(Job::Tables, Target::Tables);
    }

    pub fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn schemas(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for t in &self.tables {
            if !out.contains(&t.schema) {
                out.push(t.schema.clone());
            }
        }
        out
    }

    pub fn open_table(&mut self, t: &TableRef, view: View) {
        if let Some(i) = self.tabs.iter().position(
            |x| matches!(&x.kind, TabKind::Table { schema, name, .. } if *schema == t.schema && *name == t.name),
        ) {
            self.active = i;
            self.tabs[i].view = view;
            return;
        }
        self.new_table_tab(t, view, None);
    }

    /// A link never retargets an existing tab, even for a self-reference.
    pub fn open_reference(&mut self, id: u64, from: &str, value: Option<Cell>) -> Result<(), String> {
        let tab = self.tab(id).ok_or("Source tab closed")?;
        let (schema, _, _) = tab.table().ok_or("Not a table")?;
        let (table, column) = tab.info.as_ref().and_then(|i| i.references.get(from)).ok_or("Reference unavailable")?;
        let target = self
            .tables
            .iter()
            .find(|t| t.kind == RelKind::Table && t.schema == schema && t.name.eq_ignore_ascii_case(table))
            .cloned()
            .ok_or_else(|| format!("Referenced table {table} is unavailable"))?;
        if value.as_ref().is_some_and(|v| !can_follow(self.driver(), v)) {
            return Err("Unsupported reference value".into());
        }
        let view = if value.is_some() { View::Data } else { View::Structure };
        let filter = value.map(|v| (column.clone(), v));
        self.new_table_tab(&target, view, filter);
        Ok(())
    }

    fn new_table_tab(&mut self, t: &TableRef, view: View, filter: Option<(String, Cell)>) {
        let id = next_tab_id();
        let mut tab = Tab::new(
            id,
            t.name.clone(),
            TabKind::Table { schema: t.schema.clone(), name: t.name.clone(), rel: t.kind },
        );
        tab.page_size = self.page_size;
        tab.view = view;
        tab.pending_reference = filter;
        tab.loading = true;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        // Structure first: the page query orders by the primary key once it is known.
        self.submit(Job::Info { schema: t.schema.clone(), table: t.name.clone() }, Target::Info(id));
    }

    pub fn new_query(&mut self, sql: &str) {
        let id = next_tab_id();
        let n = self.tabs.iter().filter(|t| t.is_query())
            .filter_map(|t| t.title.strip_prefix("Query ")?.parse::<u64>().ok())
            .max().unwrap_or(0) + 1;
        let mut tab = Tab::new(id, format!("Query {}", n), TabKind::Query);
        tab.sql = sql.to_string();
        let len = tab.sql.chars().count();
        tab.cursor = (len, len);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }

    pub fn close_tab(&mut self, i: usize) {
        if i < self.tabs.len() && !self.tabs[i].write_in_flight() {
            let id = self.tabs[i].id;
            self.tabs.remove(i);
            self.pending.retain(|_, t| !matches!(t, Target::Info(x) | Target::Page { id: x, .. } | Target::Script(x) | Target::More(x, _) | Target::Apply(x) if *x == id));
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            } else if self.active > i {
                self.active -= 1;
            }
        }
    }

    // Edits refer to row positions on the current page. Guard before changing
    // the query or the offset, including refreshes from keyboard shortcuts.
    fn navigation_tab(&mut self, id: u64) -> Option<&mut Tab> {
        let tab = self.tab_mut(id)?;
        if tab.loading {
            return None;
        }
        tab.navigation_blocked = tab.has_edits();
        (!tab.navigation_blocked).then_some(tab)
    }

    /// Reload a table tab: structure then the current page.
    pub fn reload(&mut self, id: u64) {
        let Some(tab) = self.navigation_tab(id) else { return };
        let Some((schema, name, _)) = tab.table() else { return };
        let job = Job::Info { schema: schema.to_string(), table: name.to_string() };
        tab.loading = true;
        tab.error = None;
        self.submit(job, Target::Info(id));
    }

    fn load_page(&mut self, id: u64) {
        self.request_page(id, false);
    }

    fn request_page(&mut self, id: u64, retry: bool) {
        let Some(tab) = self.tab_mut(id) else { return };
        let Some(q) = page_query(tab, tab.page_size) else { return };
        tab.loading = true;
        tab.error = None;
        let job = Job::Page { query: q, keys: tab.page_keys(), count_rows: tab.count_rows };
        self.submit(job, Target::Page { id, started: std::time::Instant::now(), retry });
    }

    /// Build and apply the WHERE clause from the filter bar.
    pub fn apply_filter(&mut self, id: u64) {
        let driver = self.driver();
        let Some(tab) = self.navigation_tab(id) else { return };
        let cols = table_columns(tab);
        let clauses: Option<Vec<_>> = tab.filters.iter().map(|f| filter_sql(driver, &cols, f)).collect();
        // Never broaden a compound filter by dropping an incomplete condition.
        if clauses.is_none() && tab.filters.len() > 1 {
            return;
        }
        tab.applied_filter = clauses.map(|parts| parts.join(if tab.filter_any { " OR " } else { " AND " }));
        tab.offset = 0;
        self.load_page(id);
    }

    pub fn clear_filter(&mut self, id: u64) {
        let Some(tab) = self.navigation_tab(id) else { return };
        tab.filters = vec![Filter::default()];
        tab.filter_any = false;
        tab.applied_filter = None;
        tab.offset = 0;
        self.load_page(id);
    }

    pub fn sort_by(&mut self, id: u64, col: usize, extend: bool) {
        let extend = extend && self.driver().filterable();
        let Some(tab) = self.navigation_tab(id) else { return };
        let Some(name) = tab.page.as_ref().and_then(|p| p.columns.get(col)).cloned() else { return };
        if !extend {
            tab.sort.truncate(1);
            tab.sort.retain(|(c, _)| *c == name);
        }
        match tab.sort.iter().position(|(c, _)| *c == name) {
            Some(i) if tab.sort[i].1 => tab.sort[i].1 = false,
            Some(i) => {
                tab.sort.remove(i);
            }
            None => tab.sort.push((name, true)),
        }
        tab.offset = 0;
        self.load_page(id);
    }

    pub fn go_page(&mut self, id: u64, delta: i64) {
        let Some(tab) = self.navigation_tab(id) else { return };
        let max = tab.total.map(|t| t as i64).unwrap_or(i64::MAX);
        let next = (tab.offset as i64 + delta * tab.page_size as i64).max(0);
        if next >= max && delta > 0 {
            return;
        }
        tab.offset = next as usize;
        self.load_page(id);
    }

    pub fn set_page_size(&mut self, id: u64, size: usize) {
        let Some(tab) = self.navigation_tab(id) else { return };
        tab.offset = 0;
        tab.page_size = size;
        self.load_page(id);
    }

    pub fn toggle_row_count(&mut self, id: u64) {
        let Some(tab) = self.navigation_tab(id) else { return };
        tab.count_rows = !tab.count_rows;
        self.load_page(id);
    }

    /// The statements that write a tab's pending edits.
    pub fn commit_statements(&self, id: u64) -> Result<Vec<String>, String> {
        let tab = self.tab(id).ok_or("Tab closed")?;
        let (schema, name, rel) = tab.table().ok_or("Not a table")?;
        if rel == RelKind::View {
            return Err("Views are read-only.".into());
        }
        let page = tab.page.as_ref().ok_or("Nothing loaded")?;
        let pk = tab.info.as_ref().map(|i| i.pk_columns()).unwrap_or_default();
        build_commit(self.driver(), schema, name, page, &pk, &tab.edits)
    }

    pub fn apply(&mut self, id: u64, statements: Vec<String>) {
        let Some(tab) = self.tab_mut(id) else { return };
        if tab.loading || tab.edits.is_empty() {
            return;
        }
        tab.loading = true;
        self.submit(Job::Apply { statements }, Target::Apply(id));
    }

    /// The statements a Run would execute: the selection, the statement under the cursor,
    /// or (when `all`) every statement in the editor.
    pub fn statements_to_run(&self, id: u64, all: bool) -> Vec<String> {
        let Some(tab) = self.tab(id) else { return Vec::new() };
        let (a, b) = tab.cursor;
        let (lo, hi) = (a.min(b), a.max(b));
        if !all && hi > lo {
            let sel: String = tab.sql.chars().skip(lo).take(hi - lo).collect();
            return self.driver().statements(&sel).into_iter().map(|s| s.2).collect();
        }
        let stmts = self.driver().statements(&tab.sql);
        if all {
            return stmts.into_iter().map(|s| s.2).collect();
        }
        // The statement that contains the cursor, else the last one before it.
        let pick = stmts
            .iter()
            .find(|s| lo >= s.0 && lo <= s.1)
            .or_else(|| stmts.iter().rev().find(|s| s.1 <= lo))
            .or_else(|| stmts.first());
        pick.map(|s| vec![s.2.clone()]).unwrap_or_default()
    }

    pub fn loading_more(&self, id: u64, index: usize) -> bool {
        self.pending.values().any(|t| matches!(t, Target::More(t, i) if *t == id && *i == index))
    }

    pub fn load_more(&mut self, id: u64, index: usize) {
        let Some(tab) = self.tab(id) else { return };
        let Some(rs) = tab.results.get(index) else { return };
        if tab.script.is_none() && rs.more.is_some() && !self.loading_more(id, index) {
            self.submit(Job::More(rs.clone()), Target::More(id, index));
        }
    }

    pub fn run_script(&mut self, id: u64, statements: Vec<String>) {
        let Some(tab) = self.tab_mut(id) else { return };
        if tab.script.is_some() || statements.is_empty() {
            return;
        }
        let control = ScriptControl::default();
        tab.script = Some(control.clone());
        tab.messages.clear();
        tab.results.clear();
        tab.shown = 0;
        tab.show_messages = false;
        tab.result_sort = None;
        tab.result_grid = GridState::default();
        // Replies for the previous run must never append to the new result at the same index.
        self.pending.retain(|_, t| !matches!(t, Target::More(x, _) if *x == id));
        self.submit(Job::Script { statements, control }, Target::Script(id));
    }

    pub fn cancel_script(&mut self, id: u64) {
        let Some(tab) = self.tab_mut(id) else { return };
        if tab.script.as_ref().is_some_and(ScriptControl::cancel) {
            tab.script = None;
            tab.messages = vec![(false, "Query canceled before execution.".into())];
            tab.show_messages = true;
            // The worker will skip this job. Ignore its eventual reply if the user has rerun the tab.
            self.pending.retain(|_, target| !matches!(target, Target::Script(t) if *t == id));
        }
    }

    /// Route finished jobs to their tabs. Returns a status line when something finished.
    pub fn poll(&mut self) -> Option<String> {
        let mut status = None;
        for reply in self.session.poll() {
            let Some(target) = self.pending.remove(&reply.ticket) else { continue };
            match (target, reply.outcome) {
                (Target::Connect, Outcome::Connected { version }) => {
                    self.state = ConnState::Ready;
                    self.version = version;
                    self.refresh_tables();
                    status = Some(format!("Connected to {}", self.cfg.name));
                }
                (Target::Connect, Outcome::Failed(e)) => {
                    self.state = ConnState::Failed(e);
                    self.tables_loading = false;
                }
                (Target::Tables, Outcome::Tables(t)) => {
                    self.tables = t;
                    self.tables_error = None;
                    self.tables_loading = self.pending.values().any(|t| matches!(t, Target::Tables));
                }
                (Target::Tables, Outcome::Failed(e)) => {
                    self.tables_loading = self.pending.values().any(|t| matches!(t, Target::Tables));
                    if !self.tables_loading {
                        status = Some(format!("Could not list tables: {}", e));
                        self.tables_error = Some(e);
                    }
                }
                (Target::Info(id), Outcome::Info(info)) => {
                    let driver = self.driver();
                    if let Some(tab) = self.tab_mut(id) {
                        if let Some((column, value)) = &tab.pending_reference {
                            let Some(i) = info.columns.iter().position(|c| c.name.eq_ignore_ascii_case(column)) else {
                                tab.error = Some(format!("Referenced column {column} is unavailable"));
                                tab.loading = false;
                                continue;
                            };
                            let key = driver.quote_ident(&info.columns[i].name);
                            tab.applied_filter = Some(format!("{} = {}", key, driver.literal(value)));
                            tab.filters[0] =
                                Filter { column: i + 1, op: FilterOp::Equals, value: value.display_exact() };
                            tab.pending_reference = None;
                        }
                        // Default order: primary key, so pages are stable.
                        if tab.sort.is_empty() {
                            if let Some(pk) = info.pk_columns().first() {
                                tab.sort.push((pk.clone(), true));
                            }
                        }
                        tab.info = Some(info);
                    }
                    self.load_page(id);
                }
                (Target::Info(id), Outcome::Failed(e)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        // Never allow editing or following links through obsolete column metadata.
                        tab.info = None;
                        tab.page = None;
                        tab.total = None;
                        tab.error = Some(e);
                        tab.loading = false;
                    }
                }
                (Target::Page { id, started, retry }, Outcome::Page { mut rows, total }) => {
                    // Include queueing, fetching the count and delivery back to the UI.
                    rows.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                    if let Some(tab) = self.tab_mut(id) {
                        tab.loading = false;
                        if tab.has_edits() {
                            tab.navigation_blocked = true;
                            continue;
                        }
                        if rows.rows.is_empty() && tab.offset > 0 {
                            if let Some(count) = total.filter(|&n| n <= tab.offset as u64) {
                                tab.offset = count.saturating_sub(1) as usize / tab.page_size * tab.page_size;
                                self.load_page(id);
                                continue;
                            } else if !tab.count_rows {
                                // Try the previous page once, then restart after a bulk deletion.
                                tab.offset = if retry { 0 } else { tab.offset.saturating_sub(tab.page_size) };
                                self.request_page(id, true);
                                continue;
                            }
                        }
                        status = Some(format!("{} · {} rows · {:.1} ms", tab.title, rows.rows.len(), rows.elapsed_ms));
                        tab.page = Some(rows);
                        tab.total = total;
                    }
                }
                (Target::Page { id, .. }, Outcome::Failed(e)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.error = Some(e);
                        tab.loading = false;
                    }
                }
                (Target::More(id, index), Outcome::More(next)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.append_more(index, next);
                    }
                }
                (Target::More(id, index), Outcome::Failed(e)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        let message = format!("Could not load more rows for Result {}: {e}", index + 1);
                        status = Some(message.clone());
                        tab.messages.push((false, message));
                    }
                }
                (Target::Script(id), Outcome::Script { results, error, canceled }) => {
                    let mut wrote = false;
                    let driver = self.cfg.driver;
                    if let Some(tab) = self.tab_mut(id) {
                        tab.script = None;
                        tab.messages.clear();
                        for rs in &results {
                            let head = one_line(&rs.sql, 80);
                            if rs.has_rows() {
                                tab.messages.push((
                                    true,
                                    format!("{} — {} · {:.1} ms", head, rs.row_label(), rs.elapsed_ms),
                                ));
                            } else {
                                if !driver.reads_only(&rs.sql) {
                                    wrote = true;
                                }
                                tab.messages.push((
                                    true,
                                    format!(
                                        "{} — {} rows affected · {:.1} ms",
                                        head,
                                        rs.affected.unwrap_or(0),
                                        rs.elapsed_ms
                                    ),
                                ));
                            }
                        }
                        let ok = results.len();
                        if canceled {
                            let message = if ok == 0 {
                                "Query canceled."
                            } else {
                                "Query canceled. Earlier statements may have changed data."
                            };
                            tab.messages.push((false, message.into()));
                        }
                        if let Some(e) = &error {
                            tab.messages.push((false, e.clone()));
                        }
                        let with_rows: Vec<_> =
                            results.into_iter().filter(|r| r.has_rows()).map(std::sync::Arc::new).collect();
                        tab.shown = with_rows.len().saturating_sub(1);
                        tab.result_sort = None;
                        tab.result_grid = GridState::default();
                        tab.show_messages = with_rows.is_empty() || error.is_some() || canceled;
                        tab.results = with_rows;
                        status = Some(match &error {
                            None if canceled => "Query canceled".into(),
                            Some(_) => format!("Query failed after {} statement(s)", ok),
                            None => format!("Query OK · {} statement(s)", ok),
                        });
                    }
                    if wrote {
                        self.refresh_tables();
                    }
                }
                (Target::Script(id), Outcome::Failed(e)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.script = None;
                        tab.messages = vec![(false, e)];
                        tab.show_messages = true;
                    }
                }
                (Target::Apply(id), Outcome::Applied { affected }) => {
                    status = Some(format!("Changes committed · {} rows affected", affected));
                    if let Some(tab) = self.tab_mut(id) {
                        tab.edits.clear();
                    }
                    self.load_page(id);
                }
                (Target::Apply(id), Outcome::Failed(e)) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.loading = false;
                        tab.error = Some(format!("Commit failed, nothing was changed.\n{}", e));
                    }
                    status = Some("Commit failed".into());
                }

                _ => {}
            }
        }
        if status.is_some() {
            self.last_status = status.clone();
        }
        status
    }
}

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

/// Remote SQLite adapters also represent binary previews as Text.
pub(crate) fn can_follow(driver: Driver, value: &Cell) -> bool {
    match value {
        Cell::Int(_) => true,
        Cell::Real(n) => n.is_finite(),
        Cell::Text(s) => driver == Driver::Sqlite && !s.contains(['\0', '\u{fffd}']),
        Cell::Null | Cell::Blob(_) => false,
    }
}

/// Column names for the filter bar: from the structure, else from the loaded page.
pub fn table_columns(tab: &Tab) -> Vec<String> {
    if let Some(info) = &tab.info {
        if !info.columns.is_empty() {
            return info.columns.iter().map(|c| c.name.clone()).collect();
        }
    }
    tab.page.as_ref().map(|p| p.columns.clone()).unwrap_or_default()
}

pub fn page_query(tab: &Tab, page_size: usize) -> Option<PageQuery> {
    let (schema, name, _) = tab.table()?;
    Some(PageQuery {
        schema: schema.to_string(),
        table: name.to_string(),
        filter: tab.applied_filter.clone(),
        order: tab.sort.first().cloned(),
        limit: page_size,
        offset: tab.offset,
    })
}

pub fn filter_sql(driver: Driver, cols: &[String], f: &Filter) -> Option<String> {
    let v = f.value.trim();
    if f.op.needs_value() && v.is_empty() {
        return None;
    }
    let lit = driver.quote_str(v);
    let one = |col: &str| -> String {
        let q = driver.quote_ident(col);
        match f.op {
            FilterOp::Contains => {
                format!("LOWER({}) LIKE LOWER({})", driver.as_text(&q), driver.quote_str(&format!("%{}%", v)))
            }
            FilterOp::Equals => format!("{} = {}", q, lit),
            FilterOp::NotEquals => format!("{} <> {}", q, lit),
            FilterOp::Greater => format!("{} > {}", q, lit),
            FilterOp::Less => format!("{} < {}", q, lit),
            FilterOp::Like => format!("{} LIKE {}", driver.as_text(&q), lit),
            FilterOp::IsNull => format!("{} IS NULL", q),
            FilterOp::NotNull => format!("{} IS NOT NULL", q),
        }
    };
    if f.column == 0 {
        if cols.is_empty() || !f.op.available_for(f.column) {
            return None;
        }
        // "Any column": text comparisons only, joined with OR.
        let any = |col: &str| -> String {
            let t = driver.as_text(&driver.quote_ident(col));
            match f.op {
                FilterOp::Equals => format!("{} = {}", t, lit),
                FilterOp::NotEquals => format!("{} <> {}", t, lit),
                FilterOp::Like => format!("{} LIKE {}", t, lit),
                FilterOp::IsNull | FilterOp::NotNull => one(col),
                _ => format!("LOWER({}) LIKE LOWER({})", t, driver.quote_str(&format!("%{}%", v))),
            }
        };
        let parts: Vec<String> = cols.iter().map(|c| any(c)).collect();
        Some(format!("({})", parts.join(" OR ")))
    } else {
        cols.get(f.column - 1).map(|c| one(c))
    }
}

pub fn build_commit(
    driver: Driver,
    schema: &str,
    table: &str,
    page: &ResultSet,
    pk: &[String],
    edits: &Edits,
) -> Result<Vec<String>, String> {
    let target = driver.qualified(schema, table);
    let mut out = Vec::new();
    let touches_existing = !edits.changed.is_empty() || !edits.deleted.is_empty();
    let pk_idx: Vec<usize> = pk.iter().filter_map(|c| page.col(c)).collect();
    if touches_existing && (pk.is_empty() || pk_idx.len() != pk.len()) {
        return Err("This table has no primary key, so rows cannot be updated or deleted safely. \
                    Use the SQL editor instead."
            .into());
    }
    let where_for = |r: usize| -> String {
        pk_idx
            .iter()
            .map(|&i| format!("{} = {}", driver.quote_ident(&page.columns[i]), driver.literal(&page.rows[r][i])))
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    for r in &edits.deleted {
        out.push(format!("DELETE FROM {} WHERE {}", target, where_for(*r)));
    }
    let mut by_row: std::collections::BTreeMap<usize, Vec<(usize, &Cell)>> = Default::default();
    for ((r, c), v) in &edits.changed {
        if !edits.deleted.contains(r) {
            by_row.entry(*r).or_default().push((*c, v));
        }
    }
    for (r, sets) in by_row {
        let assigns: Vec<String> = sets
            .iter()
            .map(|(c, v)| format!("{} = {}", driver.quote_ident(&page.columns[*c]), driver.literal(v)))
            .collect();
        out.push(format!("UPDATE {} SET {} WHERE {}", target, assigns.join(", "), where_for(r)));
    }
    for row in &edits.inserted {
        let mut names = Vec::new();
        let mut values = Vec::new();
        for (c, v) in row.iter().enumerate() {
            if let Some(v) = v {
                names.push(driver.quote_ident(&page.columns[c]));
                values.push(driver.literal(v));
            }
        }
        if names.is_empty() {
            out.push(driver.insert_defaults(&target));
        } else {
            out.push(format!("INSERT INTO {} ({}) VALUES ({})", target, names.join(", "), values.join(", ")));
        }
    }
    Ok(out)
}

/// True for statements that change schema objects (so the table list should refresh).
#[allow(dead_code)]
pub fn is_ddl(sql: &str) -> bool {
    matches!(first_keyword(sql).as_str(), "CREATE" | "DROP" | "ALTER" | "RENAME" | "TRUNCATE")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> ResultSet {
        ResultSet {
            columns: vec!["id".into(), "name".into()],
            rows: vec![vec![Cell::Int(1), Cell::Text("a".into())], vec![Cell::Int(2), Cell::Text("b".into())]],
            ..Default::default()
        }
    }

    #[test]
    fn result_counts_identify_partial_data() {
        let mut rs = page();
        assert_eq!(rs.row_label(), "2 rows");
        rs.rows.pop();
        rs.more = Some(crate::driver::Continuation::DynamoDb("next".into()));
        assert_eq!(rs.row_label(), "1 row (partial)");
    }

    #[test]
    fn commit_builds_delete_update_insert() {
        let mut e = Edits::default();
        e.deleted.insert(1);
        e.changed.insert((0, 1), Cell::Text("it's".into()));
        e.changed.insert((1, 1), Cell::Text("ignored".into()));
        e.inserted.push(vec![None, Some(Cell::Text("new".into()))]);
        let s = build_commit(Driver::Postgres, "public", "t", &page(), &["id".into()], &e).unwrap();
        assert_eq!(
            s,
            vec![
                "DELETE FROM \"public\".\"t\" WHERE \"id\" = 2",
                "UPDATE \"public\".\"t\" SET \"name\" = 'it''s' WHERE \"id\" = 1",
                "INSERT INTO \"public\".\"t\" (\"name\") VALUES ('new')",
            ]
        );
    }

    #[test]
    fn commit_refuses_updates_without_primary_key() {
        let mut e = Edits::default();
        e.changed.insert((0, 1), Cell::Null);
        assert!(build_commit(Driver::Sqlite, "main", "t", &page(), &[], &e).is_err());
        let mut ins = Edits::default();
        ins.inserted.push(vec![None, None]);
        assert_eq!(
            build_commit(Driver::MySql, "db", "t", &page(), &[], &ins).unwrap(),
            vec!["INSERT INTO `db`.`t` () VALUES ()"]
        );
    }

    #[test]
    fn filters() {
        let cols = vec!["id".to_string(), "name".to_string()];
        for op in [FilterOp::Greater, FilterOp::Less] {
            let mut f = Filter { column: 0, op, value: "10".into() };
            assert!(filter_sql(Driver::Sqlite, &cols, &f).is_none());
            f.column = 1;
            assert!(filter_sql(Driver::Sqlite, &cols, &f).unwrap().contains(op.label()));
        }
        let f = Filter { column: 2, op: FilterOp::Equals, value: "x'y".into() };
        assert_eq!(filter_sql(Driver::Postgres, &cols, &f).unwrap(), "\"name\" = 'x''y'");
        let f = Filter { column: 0, op: FilterOp::Contains, value: "ab".into() };
        assert_eq!(
            filter_sql(Driver::MySql, &cols, &f).unwrap(),
            "(LOWER(CAST(`id` AS CHAR)) LIKE LOWER('%ab%') OR LOWER(CAST(`name` AS CHAR)) LIKE LOWER('%ab%'))"
        );
        let f = Filter { column: 1, op: FilterOp::IsNull, value: String::new() };
        assert_eq!(filter_sql(Driver::Sqlite, &cols, &f).unwrap(), "\"id\" IS NULL");
        let f = Filter { column: 1, op: FilterOp::Equals, value: " ".into() };
        assert!(filter_sql(Driver::Sqlite, &cols, &f).is_none());
    }

    #[test]
    fn page_query_shape() {
        let mut t = Tab::new(
            1,
            "t".into(),
            TabKind::Table { schema: "main".into(), name: "users".into(), rel: RelKind::Table },
        );
        t.sort.push(("id".into(), false));
        t.offset = 300;
        let (sel, count) = Driver::Sqlite.page_sql(&page_query(&t, 300).unwrap());
        assert_eq!(sel, "SELECT * FROM \"users\" ORDER BY \"id\" DESC LIMIT 300 OFFSET 300");
        assert_eq!(count, "SELECT COUNT(*) FROM \"users\"");
    }
}

#[cfg(test)]
mod flow_tests {
    use super::*;
    use crate::driver::SslPref;

    #[track_caller]
    fn wait(ws: &mut Workspace, done: impl Fn(&Workspace) -> bool) {
        for _ in 0..500 {
            ws.poll();
            if done(ws) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out");
    }

    #[test]
    fn load_more_preserves_failed_pages_and_ignores_superseded_jobs() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 50);
        wait(&mut ws, |w| !w.busy());
        ws.new_query("");
        let id = ws.active_tab().unwrap().id;
        let page = ResultSet {
            columns: vec!["z".into()],
            rows: vec![vec![Cell::Int(2)]],
            more: Some(crate::driver::Continuation::DynamoDb("next".into())),
            ..Default::default()
        };
        ws.tab_mut(id).unwrap().results.push(page.clone().into());
        // SQLite rejects the synthetic continuation. The result and token stay available for retry.
        ws.load_more(id, 0);
        ws.load_more(id, 0);
        assert_eq!(ws.session.in_flight, 1);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab_mut(id).unwrap();
        assert_eq!(tab.results[0].rows, page.rows);
        assert!(tab.results[0].more.is_some() && !tab.messages.last().unwrap().0);
        tab.result_sort = Some((0, true));
        tab.append_more(0, ResultSet {
            columns: vec!["z".into(), "a".into()],
            rows: vec![vec![Cell::Int(1), Cell::Int(4)]],
            ..Default::default()
        });
        assert_eq!(tab.results[0].rows[1], [Cell::Int(2), Cell::Null]);
        assert!(tab.results[0].more.is_none());
        tab.results.push(page.into());
        ws.load_more(id, 1);
        ws.run_script(id, vec!["SELECT 3".into()]);
        assert!(!ws.loading_more(id, 1));
        wait(&mut ws, |w| !w.busy());
        assert_eq!(ws.tab(id).unwrap().results[0].rows, [vec![Cell::Int(3)]]);
    }

    #[test]
    fn cancel_queued_and_running_sqlite_queries_without_affecting_the_next_job() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 50);
        wait(&mut ws, |w| !w.busy());
        ws.new_query("");
        let a = ws.active_tab().unwrap().id;
        let slow = "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000000)
                    SELECT sum(x) FROM n";
        ws.run_script(a, vec![slow.into(), "CREATE TABLE skipped_a(id)".into()]);
        let active = ws.tab(a).unwrap().script.clone().unwrap();
        wait(&mut ws, |_| active.status().0 == "Running…");
        ws.new_query("");
        let b = ws.active_tab().unwrap().id;
        ws.run_script(b, vec!["CREATE TABLE skipped_b(id)".into()]);
        assert_eq!(ws.tab(b).unwrap().script.as_ref().unwrap().status().0, "Queued");
        ws.cancel_script(b);
        assert!(!ws.tab(b).unwrap().write_in_flight());
        assert!(ws.tab(a).unwrap().write_in_flight());
        assert_eq!(active.status().0, "Running…");
        ws.run_script(b, vec!["SELECT count(*) FROM sqlite_master WHERE name LIKE 'skipped_%'".into()]);
        ws.cancel_script(a);
        wait(&mut ws, |w| !w.busy());
        let first = ws.tab(a).unwrap();
        assert!(first.results.is_empty());
        assert_eq!(first.messages, vec![(false, "Query canceled.".to_owned())]);
        assert_eq!(ws.tab(b).unwrap().results[0].rows[0][0], Cell::Int(0));
        assert!(!active.cancel(), "a past control must not interrupt a later job");
    }

    #[test]
    fn retry_table_listing_clears_the_error_even_when_the_database_is_empty() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 50);
        wait(&mut ws, |w| !w.busy());
        ws.tables_error = Some("Could not read schema".into());
        ws.refresh_tables();
        assert!(ws.tables_loading && ws.tables_error.is_none());
        wait(&mut ws, |w| !w.busy());
        assert!(ws.tables.is_empty() && !ws.tables_loading && ws.tables_error.is_none());
    }

    #[test]
    fn query_titles_stay_distinct_after_closing_a_tab() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 100);
        ws.new_query("");
        ws.new_query("");
        ws.close_tab(0);
        ws.new_query("");
        assert_eq!(ws.tabs[0].title, "Query 2");
        assert_eq!(ws.tabs[1].title, "Query 3");
    }

    #[test]
    fn editor_ids_are_unique_across_sessions() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let open = || {
            let mut ws = Workspace::open(cfg.clone(), &egui::Context::default(), 100);
            ws.new_query("");
            ws.active_tab().unwrap().id
        };
        assert_ne!(open(), open());
    }

    #[test]
    fn structure_retry_replaces_stale_metadata_after_refresh_fails() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let ctx = egui::Context::default();
        crate::widgets::install_fonts(&ctx);
        let mut ws = Workspace::open(cfg, &ctx, 50);
        ws.new_query("CREATE TABLE items(old_col); CREATE VIEW v AS SELECT * FROM items;");
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let view = ws.tables.iter().find(|t| t.name == "v").unwrap().clone();
        ws.open_table(&view, View::Structure);
        wait(&mut ws, |w| !w.busy());
        let id = ws.active_tab().unwrap().id;
        let draw = |ws: &mut Workspace, events| {
            ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    crate::views::table_view(ui, &crate::Palette::dark(), &Default::default(), ws, &mut vec![]);
                });
            }).shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        draw(&mut ws, vec![]);
        let before = draw(&mut ws, vec![]);
        assert!(before.iter().any(|(label, _)| label == "old_col"));
        assert!(before.iter().any(|(label, _)| label == "No indexes"));
        // Exercise the other adapters' presentation without contacting an external server.
        for driver in [Driver::Redis, Driver::Vertica, Driver::Elasticsearch] {
            ws.cfg.driver = driver;
            let labels = draw(&mut ws, vec![]);
            assert!(labels.iter().any(|(label, _)| label == "Index information unavailable"));
            assert!(!labels.iter().any(|(label, _)| label == "Indexes (0)"));
        }
        ws.cfg.driver = Driver::BigQuery;
        assert!(draw(&mut ws, vec![]).iter().any(|(label, _)| label == "No partitioning or clustering"));
        ws.cfg.driver = Driver::Sqlite;
        ws.tab_mut(id).unwrap().info.as_mut().unwrap().read_indexes(Err("permission denied".into()));
        let partial = draw(&mut ws, vec![]);
        assert!(partial.iter().any(|(label, _)| label == "old_col"));
        assert!(partial.iter().any(|(label, _)| label == "Could not load indexes"));
        assert!(!partial.iter().any(|(label, _)| label == "No indexes"));
        ws.run_script(query, vec!["DROP TABLE items".into()]);
        wait(&mut ws, |w| !w.busy());
        ws.reload(id);
        wait(&mut ws, |w| !w.busy());
        assert!(ws.tab(id).unwrap().error.is_some() && ws.tab(id).unwrap().page.is_none());
        let failed = draw(&mut ws, vec![]);
        assert!(!failed.iter().any(|(label, _)| label == "old_col" || label == "Copy"));
        let pos = failed.iter().find(|(label, _)| label == "Retry").unwrap().1 + egui::vec2(6.0, 4.0);
        ws.run_script(query, vec!["CREATE TABLE items(new_col)".into()]);
        wait(&mut ws, |w| !w.busy());
        for pressed in [true, false] {
            let click = egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            draw(&mut ws, vec![egui::Event::PointerMoved(pos), click]);
        }
        wait(&mut ws, |w| !w.busy());
        assert!(draw(&mut ws, vec![]).iter().any(|(label, _)| label == "new_col"));
    }

    #[test]
    fn foreign_key_links_open_independent_tabs_with_an_exact_filter() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 1);
        ws.new_query(
            r#"CREATE TABLE "owner(1)" ("key name" TEXT PRIMARY KEY);
               CREATE TABLE items(id INTEGER PRIMARY KEY, owner TEXT REFERENCES "owner(1)"("key name"));
               INSERT INTO "owner(1)" VALUES ('  O''Brien  '), ('O''Brien');
               INSERT INTO items VALUES (1, NULL), (2, '  O''Brien  ');"#,
        );
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let parent = ws.tables.iter().find(|t| t.name == "owner(1)").unwrap().clone();
        let child = ws.tables.iter().find(|t| t.name == "items").unwrap().clone();
        ws.open_table(&parent, View::Data);
        wait(&mut ws, |w| !w.busy());
        let existing = ws.active_tab().unwrap().id;
        ws.open_table(&child, View::Data);
        wait(&mut ws, |w| !w.busy());
        let source = ws.active_tab().unwrap().id;
        ws.tab_mut(source).unwrap().filters[0] = Filter { column: 1, op: FilterOp::Greater, value: "0".into() };
        ws.apply_filter(source);
        wait(&mut ws, |w| !w.busy());
        ws.go_page(source, 1);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab_mut(source).unwrap();
        tab.grid.sel = Some((0, 1));
        tab.edits.changed.insert((0, 0), Cell::Text("3".into()));
        let value = tab.page.as_ref().unwrap().rows[0][1].clone();
        assert!(ws.open_reference(source, "owner", Some(Cell::Null)).is_err());
        assert!(ws.open_reference(source, "owner", Some(Cell::Blob(vec![1]))).is_err());
        // A missing target column must not silently remove the filter on Retry.
        ws.run_script(query, vec![r#"ALTER TABLE "owner(1)" RENAME COLUMN "key name" TO moved"#.into()]);
        wait(&mut ws, |w| !w.busy());
        ws.open_reference(source, "owner", Some(value.clone())).unwrap();
        wait(&mut ws, |w| !w.busy());
        let linked = ws.active_tab().unwrap().id;
        assert!(ws.tab(linked).unwrap().error.is_some());
        ws.run_script(query, vec![r#"ALTER TABLE "owner(1)" RENAME COLUMN moved TO "key name""#.into()]);
        wait(&mut ws, |w| !w.busy());
        ws.reload(linked);
        wait(&mut ws, |w| !w.busy());
        let related = ws.active_tab().unwrap();
        assert_ne!(related.id, existing);
        assert!(related.view == View::Data);
        assert_eq!(related.total, Some(1));
        assert_eq!(related.page.as_ref().unwrap().rows[0][0], value);
        assert_eq!(related.filters[0].column, 1);
        assert_eq!(related.filters[0].value, "  O'Brien  ");
        ws.open_reference(source, "owner", None).unwrap();
        wait(&mut ws, |w| !w.busy());
        assert!(ws.active_tab().unwrap().view == View::Structure);
        assert_eq!(ws.tabs.len(), 5);
        let original = ws.tab(source).unwrap();
        assert_eq!(original.offset, 1);
        assert_eq!(original.grid.sel, Some((0, 1)));
        assert_eq!(original.edits.count(), 1);
        assert_eq!(original.applied_filter.as_deref(), Some("\"id\" > '0'"));
        assert_eq!(ws.tab(existing).unwrap().total, Some(2));
        assert!(ws.tab(existing).unwrap().view == View::Data);
        assert!(ws.tab(existing).unwrap().applied_filter.is_none());
    }

    #[test]
    fn failed_connection_does_not_retry_by_listing_tables() {
        let cfg = ConnConfig::new(1, Driver::Sqlite);
        let ctx = egui::Context::default();
        let mut ws = Workspace::open(cfg, &ctx, 100);
        assert_eq!(ws.pending.len(), 1);
        wait(&mut ws, |w| !w.busy());
        assert!(matches!(ws.state, ConnState::Failed(_)));
        assert!(!ws.tables_loading);
        ws.cfg.path = ":memory:".into();
        ws.reconnect(&ctx);
        assert_eq!(ws.pending.len(), 1);
        wait(&mut ws, |w| !w.busy());
        assert!(matches!(ws.state, ConnState::Ready));
        assert!(!ws.tables_loading);
    }

    #[test]
    fn multi_sort_keeps_column_priority_and_breaks_ties_across_pages() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 1);
        ws.new_query("CREATE TABLE t(k TEXT PRIMARY KEY, team TEXT, score INTEGER);
                      INSERT INTO t VALUES ('c','a',1), ('b','a',2), ('a','a',2), ('d','b',3);");
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let table = ws.tables.iter().find(|t| t.name == "t").unwrap().clone();
        ws.open_table(&table, View::Data);
        wait(&mut ws, |w| !w.busy());
        let id = ws.active_tab().unwrap().id;
        let click = |ws: &mut Workspace, col, shift| {
            ws.sort_by(id, col, shift);
            wait(ws, |w| !w.busy());
        };
        click(&mut ws, 1, false);
        click(&mut ws, 2, true);
        assert_eq!(ws.tab(id).unwrap().page.as_ref().unwrap().text(0, 0), "c");
        click(&mut ws, 2, true);
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.page.as_ref().unwrap().text(0, 0), "a");
        let sql = Driver::Sqlite.page_sql_with_keys(&page_query(tab, 1000).unwrap(), &tab.page_keys()).0;
        assert!(sql.contains(r#"ORDER BY "team" ASC, "score" DESC, "k" ASC"#));
        ws.go_page(id, 1);
        // Simulate waiting behind an earlier query before the worker returns the page.
        for target in ws.pending.values_mut() {
            if let Target::Page { started, .. } = target {
                *started -= std::time::Duration::from_secs(1);
            }
        }
        wait(&mut ws, |w| !w.busy());
        assert!(ws.tab(id).unwrap().page.as_ref().unwrap().elapsed_ms >= 1000.0);
        assert_eq!(ws.tab(id).unwrap().page.as_ref().unwrap().text(0, 0), "b");
        click(&mut ws, 2, true);
        assert_eq!(ws.tab(id).unwrap().sort, [("team".to_string(), true)]);
        click(&mut ws, 0, true);
        assert_eq!(ws.tab(id).unwrap().page_keys(), [("k".to_string(), true)]);
        click(&mut ws, 2, false);
        assert_eq!(ws.tab(id).unwrap().sort, [("score".to_string(), true)]);
        assert_eq!(ws.tab(id).unwrap().offset, 0);
    }

    #[test]
    fn compound_filters_keep_the_applied_clause_for_page_and_export() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 1);
        ws.new_query("CREATE TABLE t(id INTEGER PRIMARY KEY, role TEXT);
                      INSERT INTO t VALUES (1, 'editor'), (2, 'viewer'), (3, 'editor'), (4, NULL);");
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let table = ws.tables.iter().find(|t| t.name == "t").unwrap().clone();
        ws.open_table(&table, View::Data);
        wait(&mut ws, |w| !w.busy());
        let id = ws.active_tab().unwrap().id;
        let tab = ws.tab_mut(id).unwrap();
        tab.filters = vec![
            Filter { column: 1, op: FilterOp::Greater, value: "2".into() },
            Filter { column: 2, op: FilterOp::Equals, value: "editor".into() },
        ];
        ws.apply_filter(id);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab_mut(id).unwrap();
        assert_eq!(tab.total, Some(1));
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(3));
        tab.filter_any = true;
        ws.apply_filter(id);
        wait(&mut ws, |w| !w.busy());
        assert_eq!(ws.tab(id).unwrap().total, Some(3));
        let sql = page_query(ws.tab(id).unwrap(), 1000).unwrap().filter.unwrap();
        assert!(sql.contains(" OR "));
        ws.tab_mut(id).unwrap().filters[1].value.clear();
        ws.apply_filter(id);
        assert!(!ws.busy());
        ws.go_page(id, 1);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(3));
        assert_eq!(page_query(tab, 1000).unwrap().filter, Some(sql));
        ws.clear_filter(id);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.total, Some(4));
        assert_eq!(tab.offset, 0);
        assert_eq!(tab.filters.len(), 1);
        assert!(!tab.filter_any && tab.applied_filter.is_none());
    }

    #[test]
    fn optional_row_count_preserves_paging_and_edits() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 2);
        ws.new_query("CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2), (3), (4);");
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let table = ws.tables.iter().find(|t| t.name == "t").unwrap().clone();
        ws.open_table(&table, View::Data);
        wait(&mut ws, |w| !w.busy());
        let id = ws.active_tab().unwrap().id;
        assert_eq!(ws.tab(id).unwrap().total, Some(4));
        ws.toggle_row_count(id);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.total, None);
        assert_eq!(tab.page.as_ref().unwrap().rows.len(), 2);
        assert!(tab.page.as_ref().unwrap().sql.contains("LIMIT 3"));
        ws.toggle_row_count(id);
        wait(&mut ws, |w| !w.busy());
        assert_eq!(ws.tab(id).unwrap().total, Some(4));
        ws.toggle_row_count(id);
        wait(&mut ws, |w| !w.busy());
        ws.go_page(id, 1);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab_mut(id).unwrap();
        assert_eq!(tab.total, Some(4));
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(3));
        tab.edits.deleted.extend([0, 1]);
        ws.toggle_row_count(id);
        assert!(!ws.busy() && !ws.tab(id).unwrap().count_rows);
        ws.apply(id, ws.commit_statements(id).unwrap());
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.offset, 0);
        assert_eq!(tab.total, Some(2));

        // A concurrent bulk deletion can invalidate thousands of pages.
        ws.run_script(query, vec!["DELETE FROM t".into()]);
        wait(&mut ws, |w| !w.busy());
        ws.tab_mut(id).unwrap().offset = 100_000;
        ws.load_page(id);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.offset, 0);
        assert_eq!(tab.total, Some(0));
    }

    #[test]
    fn navigation_preserves_active_and_pending_edits() {
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 1);
        ws.new_query("CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2);");
        let query = ws.active_tab().unwrap().id;
        ws.run_script(query, ws.statements_to_run(query, true));
        wait(&mut ws, |w| !w.busy());
        let table = ws.tables.iter().find(|t| t.name == "t").unwrap().clone();
        ws.open_table(&table, View::Data);
        wait(&mut ws, |w| !w.busy());
        let id = ws.active_tab().unwrap().id;
        // Changing the default (or a sibling table) must not skip the second row.
        ws.page_size = 100;
        ws.go_page(id, 1);
        wait(&mut ws, |w| !w.busy());

        // Ctrl+R / F5 arrives before the active cell has lost focus.
        ws.tab_mut(id).unwrap().grid.editing.get_or_insert_default().text = "22".into();
        ws.reload(id);
        assert!(!ws.busy());
        let tab = ws.tab_mut(id).unwrap();
        assert!(tab.navigation_blocked);
        assert_eq!(tab.grid.editing.as_ref().unwrap().text, "22");
        crate::grid::finish_edit(&mut tab.grid, &mut tab.edits, tab.page.as_ref().unwrap());
        tab.filters[0].value = "1".into();
        tab.filters.push(Filter { column: 1, op: FilterOp::NotNull, ..Default::default() });
        ws.reload(id);
        ws.apply_filter(id);
        ws.clear_filter(id);
        ws.sort_by(id, 0, true);
        ws.go_page(id, -1);
        ws.set_page_size(id, 100);
        assert!(!ws.busy());
        assert_eq!(ws.tab(id).unwrap().page_size, 1);
        let tab = ws.tab_mut(id).unwrap();
        assert_eq!(tab.offset, 1);
        assert_eq!(tab.filters[0].value, "1");
        assert_eq!(tab.filters.len(), 2);
        assert!(tab.applied_filter.is_none());
        assert_eq!(tab.sort, [("id".to_string(), true)]);
        assert_eq!(tab.edits.changed[&(0, 0)], Cell::Text("22".into()));

        // Discard enables refresh. Even a late response must not erase new edits.
        tab.edits.clear();
        ws.reload(id);
        assert!(ws.busy());
        ws.tab_mut(id).unwrap().edits.deleted.insert(0);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab_mut(id).unwrap();
        assert!(tab.edits.deleted.contains(&0));
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(2));
        tab.edits.clear();
        ws.go_page(id, -1);
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert!(!tab.navigation_blocked);
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(1));

        ws.go_page(id, 1);
        wait(&mut ws, |w| !w.busy());
        ws.tab_mut(id).unwrap().edits.deleted.insert(0);
        ws.apply(id, ws.commit_statements(id).unwrap());
        wait(&mut ws, |w| !w.busy());
        let tab = ws.tab(id).unwrap();
        assert_eq!(tab.offset, 0);
        assert_eq!(tab.total, Some(1));
        assert_eq!(tab.page.as_ref().unwrap().rows[0][0], Cell::Int(1));
    }

    #[test]
    fn open_edit_commit_reload_against_sqlite() {
        let path = std::env::temp_dir().join(format!("tabula-flow-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        crate::store::build_sample(&path).unwrap();
        // Free user 2 from foreign keys so it can be deleted.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("DELETE FROM order_items; DELETE FROM orders; DELETE FROM sessions;")
            .unwrap();
        let cfg = ConnConfig {
            id: 1,
            name: "flow".into(),
            driver: Driver::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            path: path.to_string_lossy().to_string(),
            ssl: SslPref::Disable,
            tag: String::new(),
            safe_mode: false,
            params: Default::default(),
            ssh: None,
            history: None,
        };
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 50);
        wait(&mut ws, |w| matches!(w.state, ConnState::Ready) && !w.tables_loading);
        let users = ws.tables.iter().find(|t| t.name == "users").cloned().unwrap();
        ws.open_table(&users, View::Data);
        let id = ws.tabs[0].id;
        wait(&mut ws, |w| w.tab(id).map(|t| t.page.is_some() && !t.loading).unwrap_or(false));
        {
            let tab = ws.tab(id).unwrap();
            assert_eq!(tab.page.as_ref().unwrap().rows.len(), 50);
            assert_eq!(tab.total, Some(248));
            assert_eq!(tab.sort, [("id".to_string(), true)], "pages default to primary-key order");
        }

        // Edit row 0's name, delete row 1, insert a row; commit in one transaction.
        {
            let tab = ws.tabs.iter_mut().find(|t| t.id == id).unwrap();
            tab.edits.changed.insert((0, 1), Cell::Text("renamed".into()));
            tab.edits.deleted.insert(1);
            let mut row = vec![None; 6];
            row[1] = Some(Cell::Text("new person".into()));
            row[2] = Some(Cell::Text("new@example.com".into()));
            row[3] = Some(Cell::Text("viewer".into()));
            tab.edits.inserted.push(row);
        }
        let stmts = ws.commit_statements(id).unwrap();
        assert_eq!(stmts.len(), 3);
        ws.apply(id, stmts.clone());
        ws.apply(id, stmts);
        assert_eq!(ws.pending.len(), 1, "a second Ctrl+S must not queue another write");
        wait(&mut ws, |w| w.tab(id).map(|t| !t.loading).unwrap_or(false));
        if let Some(e) = &ws.tab(id).unwrap().error {
            panic!("commit error: {}", e);
        }
        assert_eq!(ws.tab(id).unwrap().total, Some(248), "one deleted, one inserted");
        let page = ws.tab(id).unwrap().page.clone().unwrap();
        assert_eq!(page.rows[0][1], Cell::Text("renamed".into()));
        assert_ne!(page.rows[1][0], Cell::Int(2), "row 2 was deleted");

        // Filter + paging.
        {
            let tab = ws.tabs.iter_mut().find(|t| t.id == id).unwrap();
            tab.filters[0].column = 4; // role
            tab.filters[0].op = FilterOp::Equals;
            tab.filters[0].value = "viewer".into();
        }
        ws.apply_filter(id);
        wait(&mut ws, |w| w.tab(id).map(|t| !t.loading).unwrap_or(false));
        let tab = ws.tab(id).unwrap();
        assert!(tab.page.as_ref().unwrap().rows.iter().all(|r| r[3] == Cell::Text("viewer".into())));

        // Script with an error stops and reports it.
        ws.new_query("SELECT COUNT(*) FROM users; SELECT nope FROM users; SELECT 1;");
        let q = ws.tabs.last().unwrap().id;
        let stmts = ws.statements_to_run(q, true);
        assert_eq!(stmts.len(), 3);
        ws.tab_mut(q).unwrap().results.push(ResultSet::default().into());
        ws.run_script(q, stmts);
        assert!(ws.tab(q).unwrap().results.is_empty(), "no stale result available for export");
        wait(&mut ws, |w| w.tab(q).map(|t| t.script.is_none()).unwrap_or(false));
        let qt = ws.tab(q).unwrap();
        assert_eq!(qt.results.len(), 1);
        assert!(qt.messages.last().map(|m| !m.0 && m.1.contains("nope")).unwrap_or(false));

        drop(ws);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn cursor_picks_the_statement_under_it() {
        let cfg = ConnConfig {
            id: 1,
            name: "x".into(),
            driver: Driver::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            path: String::new(),
            ssl: SslPref::Disable,
            tag: String::new(),
            safe_mode: false,
            params: Default::default(),
            ssh: None,
            history: None,
        };
        let mut ws = Workspace::open(cfg, &egui::Context::default(), 50);
        ws.new_query("select 1;\nselect 2;\nselect 3");
        let id = ws.tabs[0].id;
        ws.tabs[0].cursor = (12, 12);
        assert_eq!(ws.statements_to_run(id, false), vec!["select 2"]);
        ws.tabs[0].cursor = (0, 8);
        assert_eq!(ws.statements_to_run(id, false), vec!["select 1"]);
        ws.tabs[0].cursor = (29, 29);
        assert_eq!(ws.statements_to_run(id, false), vec!["select 3"]);
    }
}
