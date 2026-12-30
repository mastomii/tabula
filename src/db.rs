// Cell values shared by the drivers and the grid, and the generated demo dataset that
// `store` writes into the bundled sample SQLite database.

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Cell {
    pub fn display(&self) -> String {
        match self {
            Cell::Null => "NULL".into(),
            Cell::Int(v) => v.to_string(),
            // Full precision: a database client must not round what it shows or copies.
            Cell::Real(v) => v.to_string(),
            Cell::Text(s) => s.clone(),
            Cell::Blob(bytes) => blob_literal(bytes, 32),
        }
    }

    /// Copy and export the complete value, including bytes omitted from a grid preview.
    pub fn display_exact(&self) -> String {
        match self {
            Cell::Blob(bytes) => blob_literal(bytes, bytes.len()),
            _ => self.display(),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Cell::Int(_) | Cell::Real(_))
    }
}

fn blob_literal(bytes: &[u8], limit: usize) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len().min(limit) * 2 + 3);
    out.push_str("X'");
    for byte in bytes.iter().take(limit) {
        write!(out, "{byte:02X}").unwrap();
    }
    if bytes.len() > limit {
        out.push('…');
    }
    out.push('\'');
    out
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub ty: String,
    pub pk: bool,
    pub notnull: bool,
    pub default: Option<String>,
    pub fk: Option<String>,
}

impl Column {
    fn new(name: &str, ty: &str) -> Self {
        Column { name: name.into(), ty: ty.into(), pk: false, notnull: false, default: None, fk: None }
    }
    fn pk(mut self) -> Self {
        self.pk = true;
        self.notnull = true;
        self
    }
    fn notnull(mut self) -> Self {
        self.notnull = true;
        self
    }
    fn default(mut self, d: &str) -> Self {
        self.default = Some(d.into());
        self
    }
    fn fk(mut self, t: &str) -> Self {
        self.fk = Some(t.into());
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TableKind {
    Table,
    View,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub kind: TableKind,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
}

/// A generated database: plain tables, written to SQLite by `store`.
#[derive(Clone, Debug, Default)]
pub struct Database {
    pub tables: Vec<Table>,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 16
    }
    fn range(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.range(items.len() as u64) as usize]
    }
}

const FIRST: [&str; 14] =
    ["amir", "bea", "chen", "dana", "elif", "farid", "greta", "hugo", "ines", "jonas", "kira", "luca", "maya", "noah"];
const LAST: [&str; 12] = [
    "haddad",
    "okafor",
    "lindqvist",
    "moreau",
    "silva",
    "tanaka",
    "novak",
    "brennan",
    "rossi",
    "khan",
    "weber",
    "adeyemi",
];
const ROLES: [&str; 4] = ["owner", "editor", "viewer", "analyst"];
const STATUS: [&str; 5] = ["pending", "paid", "shipped", "refunded", "cancelled"];
const PRODUCTS: [&str; 10] = [
    "canvas backpack",
    "steel thermos",
    "desk lamp",
    "notebook set",
    "travel mug",
    "wooden stool",
    "cable organiser",
    "felt tray",
    "ledger cover",
    "pocket scale",
];
const EVENTS: [&str; 6] = ["app_open", "query_run", "table_export", "sign_in", "search", "upgrade"];

fn stamp(day: u64) -> String {
    format!(
        "2024-{:02}-{:02} {:02}:{:02}:{:02}",
        1 + (day / 28) % 12,
        1 + day % 28,
        day % 24,
        (day * 7) % 60,
        (day * 13) % 60
    )
}

pub fn sample_database() -> Database {
    let mut rng = Rng::new(0x5EED_1234);

    let mut main_tables = Vec::new();

    // users ---------------------------------------------------------------
    let users_cols = vec![
        Column::new("id", "bigint").pk().default("nextval('users_id_seq')"),
        Column::new("name", "text").notnull(),
        Column::new("email", "text").notnull(),
        Column::new("role", "text").notnull().default("'viewer'"),
        Column::new("is_active", "boolean").notnull().default("true"),
        Column::new("created_at", "timestamp").notnull().default("now()"),
    ];
    let mut users = Vec::new();
    for i in 1..=248u64 {
        let f = rng.pick(&FIRST);
        let l = rng.pick(&LAST);
        users.push(vec![
            Cell::Int(i as i64),
            Cell::Text(format!("{} {}", f, l)),
            Cell::Text(format!("{}.{}@example.com", f, l)),
            Cell::Text(rng.pick(&ROLES).into()),
            Cell::Text(if rng.range(10) < 8 { "true" } else { "false" }.into()),
            Cell::Text(stamp(i * 3)),
        ]);
    }
    main_tables.push(Table { name: "users".into(), kind: TableKind::Table, columns: users_cols, rows: users });

    // orders ---------------------------------------------------------------
    let orders_cols = vec![
        Column::new("id", "bigint").pk(),
        Column::new("user_id", "bigint").notnull().fk("main.users(id)"),
        Column::new("total", "numeric(10,2)").notnull().default("0"),
        Column::new("status", "text").notnull().default("'pending'"),
        Column::new("created_at", "timestamp").notnull().default("now()"),
    ];
    let mut orders = Vec::new();
    for i in 1..=412u64 {
        orders.push(vec![
            Cell::Int(i as i64),
            Cell::Int(1 + rng.range(248) as i64),
            Cell::Real(rng.range(48_000) as f64 / 100.0 + 5.0),
            Cell::Text(rng.pick(&STATUS).into()),
            Cell::Text(stamp(i)),
        ]);
    }
    main_tables.push(Table { name: "orders".into(), kind: TableKind::Table, columns: orders_cols, rows: orders });

    // products -------------------------------------------------------------
    let product_cols = vec![
        Column::new("id", "bigint").pk(),
        Column::new("sku", "text").notnull(),
        Column::new("title", "text").notnull(),
        Column::new("price", "numeric(10,2)").notnull(),
        Column::new("stock", "integer").notnull().default("0"),
    ];
    let mut products = Vec::new();
    for i in 0..88u64 {
        products.push(vec![
            Cell::Int(i as i64 + 1),
            Cell::Text(format!("SKU-{:04}", 1200 + i)),
            Cell::Text(PRODUCTS[i as usize % PRODUCTS.len()].into()),
            Cell::Real(rng.range(9_000) as f64 / 100.0 + 3.0),
            Cell::Int(rng.range(180) as i64),
        ]);
    }
    main_tables.push(Table { name: "products".into(), kind: TableKind::Table, columns: product_cols, rows: products });

    // order_items ----------------------------------------------------------
    let item_cols = vec![
        Column::new("id", "bigint").pk(),
        Column::new("order_id", "bigint").notnull().fk("main.orders(id)"),
        Column::new("product_id", "bigint").notnull().fk("main.products(id)"),
        Column::new("qty", "integer").notnull().default("1"),
        Column::new("unit_price", "numeric(10,2)").notnull(),
    ];
    let mut items = Vec::new();
    for i in 1..=640u64 {
        items.push(vec![
            Cell::Int(i as i64),
            Cell::Int(1 + rng.range(412) as i64),
            Cell::Int(1 + rng.range(88) as i64),
            Cell::Int(1 + rng.range(4) as i64),
            Cell::Real(rng.range(9_000) as f64 / 100.0 + 3.0),
        ]);
    }
    main_tables.push(Table { name: "order_items".into(), kind: TableKind::Table, columns: item_cols, rows: items });

    // sessions -------------------------------------------------------------
    let session_cols = vec![
        Column::new("id", "bigint").pk(),
        Column::new("user_id", "bigint").fk("main.users(id)"),
        Column::new("ip", "inet").notnull(),
        Column::new("started_at", "timestamp").notnull().default("now()"),
    ];
    let mut sessions = Vec::new();
    for i in 1..=316u64 {
        let uid = if rng.range(18) == 0 { Cell::Null } else { Cell::Int(1 + rng.range(248) as i64) };
        sessions.push(vec![
            Cell::Int(i as i64),
            uid,
            Cell::Text(format!("10.0.{}.{}", rng.range(255), rng.range(255))),
            Cell::Text(stamp(i * 2)),
        ]);
    }
    main_tables.push(Table { name: "sessions".into(), kind: TableKind::Table, columns: session_cols, rows: sessions });

    // active_users (view) --------------------------------------------------
    let users_rows = main_tables[0].rows.clone();
    let users_columns = main_tables[0].columns.clone();
    let active_rows = users_rows.into_iter().filter(|r| matches!(&r[4], Cell::Text(s) if s == "true")).collect();
    main_tables.push(Table {
        name: "active_users".into(),
        kind: TableKind::View,
        columns: users_columns,
        rows: active_rows,
    });

    // analytics ------------------------------------------------------------
    let event_cols = vec![
        Column::new("id", "bigint").pk(),
        Column::new("name", "text").notnull(),
        Column::new("count", "integer").notnull().default("0"),
        Column::new("day", "date").notnull(),
    ];
    let mut events = Vec::new();
    for i in 1..=520u64 {
        events.push(vec![
            Cell::Int(i as i64),
            Cell::Text(rng.pick(&EVENTS).into()),
            Cell::Int(rng.range(4_000) as i64),
            Cell::Text(format!("2024-{:02}-{:02}", 1 + (i / 28) % 12, 1 + i % 28)),
        ]);
    }
    let rollup_cols = vec![
        Column::new("day", "date").pk(),
        Column::new("visits", "integer").notnull().default("0"),
        Column::new("signups", "integer").notnull().default("0"),
    ];
    let mut rollup = Vec::new();
    for i in 0..64u64 {
        rollup.push(vec![
            Cell::Text(format!("2024-{:02}-{:02}", 1 + (i / 28) % 12, 1 + i % 28)),
            Cell::Int(rng.range(9_000) as i64),
            Cell::Int(rng.range(400) as i64),
        ]);
    }
    main_tables.extend([
        Table { name: "events".into(), kind: TableKind::Table, columns: event_cols, rows: events },
        Table { name: "daily_rollup".into(), kind: TableKind::Table, columns: rollup_cols, rows: rollup },
    ]);

    Database { tables: main_tables }
}
