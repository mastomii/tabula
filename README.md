<div align="center">
<br />
<img src="assets/icon.png" width="88" height="88" alt="Tabula" />

# Tabula

**A fast, native database client for SQL, NoSQL and analytics engines.**

**[Download](#download)** &nbsp;·&nbsp; **[Engines](#supported-engines)** &nbsp;·&nbsp; **[Screenshots](#screenshots)** &nbsp;·&nbsp; **[Build](#building-from-source)**

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/table-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/table-light.png" />
  <img src="docs/screenshots/table-dark.png" width="900" alt="Tabula browsing the orders table of a SQLite database: the table list on the left, a paged data grid with typed columns on the right" />
</picture>

</div>

<br />

Tabula is one small Rust binary built on [egui](https://github.com/emilk/egui). There is no
Electron and no JVM: it starts instantly, pages through large tables without stalling, and
talks to 18 engines through a single interface.

- **One client, 18 engines** - PostgreSQL, MySQL, SQL Server, ClickHouse, MongoDB, Redis,
  DuckDB and more. See [engine coverage](#supported-engines) for test environments.
- **Over SSH** - reach databases behind a bastion with a built-in SSH tunnel: password, key file
  or agent login, host keys checked and remembered.
- **Paste a URL to connect** - `postgres://…`, `mongodb+srv://…`, `jdbc:sqlserver://…`, a libpq
  string or a file path fills in the whole connection form.
- **Edits you can review** - grid changes are collected into a commit you inspect first, then
  applied in one transaction where the engine supports it.
- **Safe mode** - production connections ask before running anything that changes data.
- **OS keychain integration** - passwords and tokens are kept in Windows Credential
  Manager, macOS Keychain or the Secret Service when available. See [storage details](#where-data-is-stored).
- **Optional master password** - encrypt every saved connection with a password only you know,
  with a recovery key in case you forget it, a lock screen and automatic lock when idle.
- **Fluid, quiet UI** - light and dark themes with a crossfade, eased hovers, sliding tabs and
  dialogs that rise into place.

<br />

## Screenshots

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/query-light.png" />
        <img src="docs/screenshots/query-dark.png" alt="A SQL query grouping orders by status, with its result grid below the editor" />
      </picture>
      <p align="center"><sub><b>Query editor</b> - syntax highlighting, run the statement under the cursor</sub></p>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/structure-light.png" />
        <img src="docs/screenshots/structure-dark.png" alt="The structure view of a table: columns with types and keys, indexes and the CREATE TABLE statement" />
      </picture>
      <p align="center"><sub><b>Structure</b> - columns, keys, indexes and DDL</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/edit-light.png" />
        <img src="docs/screenshots/edit-dark.png" alt="The data grid with one edited cell highlighted and one row marked for deletion" />
      </picture>
      <p align="center"><sub><b>Inline editing</b> - pending changes are marked until you commit</sub></p>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/picker-light.png" />
        <img src="docs/screenshots/picker-dark.png" alt="The New connection dialog listing every engine by category, with a field to paste a connection URL" />
      </picture>
      <p align="center"><sub><b>New connection</b> - pick an engine or paste a URL</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/import-light.png" />
        <img src="docs/screenshots/import-dark.png" alt="A PostgreSQL URL parsed into host, port, user, database and SSL mode in the connection form" />
      </picture>
      <p align="center"><sub><b>URL import</b> - every part of the URL lands in its field</sub></p>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/table-dark.png" />
        <img src="docs/screenshots/table-light.png" alt="The data grid in the light theme" />
      </picture>
      <p align="center"><sub><b>Light and dark</b> - both themes, switched with a crossfade</sub></p>
    </td>
  </tr>
</table>

<br />

## Supported engines

The table lists the server versions, bundled engines and emulators used for testing.

| Category | Engine | Tested against | Cargo feature |
|---|---|---|:---:|
| Relational | PostgreSQL | 16, 17 | - |
| | MySQL | 8.4 | - |
| | MariaDB | 11.8 | - |
| | Microsoft SQL Server | 2022 (16.0) | `sqlserver` |
| | CockroachDB | 26.4 | - |
| | Vertica | 9.2 | - |
| Analytics & warehouses | ClickHouse | 26.11 | - |
| | Google BigQuery | BigQuery emulator | - |
| | DuckDB | 2.0, bundled | `duckdb` |
| NoSQL, cache & search | MongoDB | 7 | `mongodb` |
| | Redis | 7 | `redis` |
| | Apache Cassandra | 5 | `cassandra` |
| | Amazon DynamoDB | DynamoDB Local | - |
| | Elasticsearch | 8.15 | - |
| | InfluxDB | 1.8, 2.10 (InfluxQL) | - |
| Embedded & edge | SQLite | bundled | - |
| | libSQL / Turso | sqld 0.24, or a local file | - |
| | Cloudflare D1 | not yet run against a live database | - |

How the non-SQL engines appear:

- **MongoDB** - databases are schemas and collections are tables. Columns are inferred from a
  sample of documents. The editor takes shell-style calls such as
  `db.users.find({age: {$gt: 30}}).sort({name: 1})`.
- **Redis** - a `keys` table and one table per value type, read with `SCAN`. The editor runs any
  command, for example `HGETALL user:1`.
- **Elasticsearch** - indices are tables and aliases are views. The editor runs SQL, or a raw
  request such as `GET /logs/_search {"query": …}`.
- **DynamoDB** - tables are browsed with `Scan`. The editor runs PartiQL.
- **InfluxDB** - measurements are tables. The editor runs InfluxQL.

> [!NOTE]
> DynamoDB and BigQuery were tested against local emulators, not the real cloud services. AWS
> request signing passes AWS's published test vectors, and BigQuery service-account sign-in is
> unit-tested. Vertica users with SHA-512 password hashing need to switch to MD5; the connection
> error explains how.

<br />

## Download

Get them from the [latest release](../../releases/latest).

| File | What it is |
| --- | --- |
| `tabula-0.5.0-setup.exe` | Installer for Windows 10 and 11 (x64). Installs for your user without asking for admin, adds a Start menu entry and can open `.sqlite` and `.duckdb` files. |
| `tabula-0.5.0-windows-x64-portable.zip` | Portable build. Unzip anywhere and run `tabula.exe`. Connections and settings stay in the `data` folder beside it. |
| `tabula-0.5.0-macos-universal.dmg` | macOS 11 or later, Apple silicon and Intel. Drag Tabula to Applications. |
| `tabula-0.5.0-macos-universal.zip` | The same app, zipped. |
| `tabula-0.5.0-linux-x86_64.tar.gz` | Linux on x86_64, glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36 and newer). Unpack and run `./install.sh` to add it to your applications menu. |
| `tabula-0.5.0-linux-aarch64.tar.gz` | The same for 64-bit ARM. |

The files are not code-signed yet. On Windows, SmartScreen may warn about an unrecognized app:
choose **More info → Run anyway**. On macOS, the first launch is blocked: right-click Tabula, choose
**Open**, then **Open** again (or use **System Settings → Privacy & Security → Open Anyway**).
`SHA256SUMS.txt` on the release page lists checksums for every file.

<br />

## Updates

In **Settings → Updates**, click **Check for updates** to check GitHub for a newer stable
release. By default, Tabula only shows a notification when an update is available.

Enable **Automatically check for and download updates** to check at startup and every
24 hours while the app is running and unlocked. A notification shows download progress.
Tabula verifies the file size and SHA-256 checksum before offering **Install** and again
when you click it. Use **Show update** to reopen a dismissed notification.

Installation always requires a click. On installed Windows copies, **Install** starts the
installer. On portable Windows, macOS and Linux, it opens the package for manual installation.

## Working with queries and tables

- **SQL editor** — Open and save SQL files from **File**. Enable **Wrap lines** per tab.
  Press `Ctrl+Space` for table names and columns from open tables with loaded metadata.
- **Query history** — Enable **File → Query history** separately for each connection.
  Search, pin or reopen a query in a new tab without running it. Choose how many recent
  queries to keep. History skips submissions over 16 KiB.
- **Query results** — Cancel queued scripts or interrupt a running SQLite query.
  Other drivers check for cancellation between statements. Use **Load more** to continue
  partial BigQuery and DynamoDB results.
- **Grid** — Combine filters with **AND** or **OR**. Shift-click headers to sort by multiple
  columns. Right-click a header to freeze or hide a column. Press `Space` on a selected
  cell to inspect the row. Open supported SQLite foreign keys in a new tab.
- **Large tables** — Disable **Count all rows** in the page-size menu or **More** to skip
  repeated counts. Export the current page or, for supported SQL tables with a primary key,
  all matching rows. You can track and cancel a background export.

> [!IMPORTANT]
> Query history is off by default. SQL can contain secrets. Without a master password,
> saved queries are plain text in `connections.json`, even when the OS keychain stores
> your connection password.

## Connecting over SSH

Turn on **Connect through an SSH server** in the connection form and enter the SSH host, user and
login method:

- **Password** - the SSH account's password.
- **Key file** - an OpenSSH, PEM or PuTTY private key, with its passphrase if it has one.
- **Agent** - keys loaded in ssh-agent, the Windows OpenSSH agent or Pageant.

Tabula forwards a local port through the SSH server to the database host and port, so the host is
the one the SSH server sees (often `localhost` or a private address). The first time you connect,
the server's host key is recorded in `known_hosts` in Tabula's data folder; keys already listed in
`~/.ssh/known_hosts` are trusted too. If a host key later changes, the connection is refused.

Every network engine works through SSH except Cassandra, which connects to every node it discovers,
and the cloud APIs (BigQuery, DynamoDB). In a URL, add `ssh=user@host:port` to use agent login:

```text
postgres://app:pw@10.0.1.20:5432/app?ssh=deploy@bastion.example.com
```

<br />

## Connecting with a URL

Choose **Import from URL…** on the welcome page, or press `Ctrl+Shift+N`, and paste any of these:

```text
postgres://user:pass@db.example.com:5432/app?sslmode=require
mysql://root@localhost/shop
sqlserver://sa:secret@localhost:1433/master
jdbc:sqlserver://sql.local:1433;databaseName=Sales;user=sa;password=…;encrypt=true
cockroachdb://root@localhost:26257/defaultdb?sslmode=disable
mongodb+srv://app:pw@cluster0.example.mongodb.net/shop
rediss://:password@cache.example.com:6380/0
clickhouse://default@localhost:8123/default
cassandra://localhost:9042/my_keyspace?datacenter=dc1
elasticsearch://elastic:pw@localhost:9200
influxdb://localhost:8086/telegraf
bigquery://my-project/my_dataset
libsql://my-db-org.turso.io?authToken=…
host=localhost port=5432 dbname=app user=me password='a b'
C:\data\app.sqlite
/home/me/analytics.duckdb
```

The engine, host, port, credentials, database and SSL mode are filled in. Review them, then save.

<br />

## Building from source

You need a recent stable Rust toolchain (1.80 or newer).

```sh
cargo run --release        # build and start with every engine
cargo test                 # unit tests (live tests are #[ignore]d)
```

The binary is written to `target/release/tabula` (`tabula.exe` on Windows, with the app icon
embedded).

<details>
<summary><b>Linux packages, optional engines and live tests</b></summary>
<br />

**Linux** needs the usual windowing and keyring development packages. On Debian or Ubuntu:

```sh
sudo apt install libxkbcommon-dev libgl1-mesa-dev libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libdbus-1-dev libssl-dev pkg-config
```

**Optional engines.** Engines with heavy client libraries are Cargo features, all on by default:

| Feature | Adds | Pulls in |
|---|---|---|
| `duckdb` | DuckDB | bundled DuckDB (a C++ build, slow the first time) |
| `sqlserver` | SQL Server | tiberius, tokio |
| `mongodb` | MongoDB | mongodb |
| `redis` | Redis | redis |
| `cassandra` | Cassandra | scylla, tokio |
| `ssh` | SSH tunnels | russh, tokio |

```sh
cargo build --release --no-default-features                       # built-in engines only
cargo build --release --no-default-features --features "mongodb redis"
```

The connection picker marks omitted engines as **Unavailable**. Hover over one to see which Cargo feature to enable.

**Live tests.** Each engine has `#[ignore]`d tests that run against a real server. The command
that starts the server is in the test's ignore message, for example:

```sh
docker run -d --rm --name tabula-test-pg -e POSTGRES_PASSWORD=tabula -p 55432:5432 postgres:17-alpine
cargo test -- --ignored live_postgres
```

**Windows packages.** With [Inno Setup 6](https://jrsoftware.org/isinfo.php) installed, this
builds the installer, the portable zip and their checksums into `dist\`:

```powershell
powershell -ExecutionPolicy Bypass -File packaging\package.ps1
```

</details>

<br />

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+P` / `Ctrl+K` | Quick finder for connections, tables, open tabs and actions |
| `Ctrl+N` | New connection |
| `Ctrl+Shift+N` | New connection from a URL |
| `Ctrl+O` | Open a SQLite or DuckDB file |
| `Ctrl+T` / `Ctrl+W` | New query tab / close tab |
| `Ctrl+Tab` | Next tab |
| `Ctrl+Shift+O` | Open a SQL file in the active workspace |
| `Ctrl+Space` | Suggest SQL table or column names |
| `Ctrl+Enter` | Run the selection or the statement under the cursor |
| `Ctrl+Shift+Enter` | Run the entire script |
| `Ctrl+S` | Save SQL in the editor or review pending grid edits for commit |
| `Ctrl+Shift+S` | Save SQL as a new file |
| `Space` | Inspect the selected grid row |
| `Ctrl+R` / `F5` | Reload |
| `Ctrl+B` | Show or hide the sidebar |

<br />

## Where data is stored

Tabula keeps everything in one data folder, chosen in this order:

| Folder | When |
| --- | --- |
| `TABULA_HOME` | The environment variable is set |
| `data` next to `tabula.exe` | That folder exists, as in the portable zip |
| `%APPDATA%\Tabula` (Windows), `~/.config/tabula` (macOS, Linux) | Otherwise, including installed copies |

The data folder holds:

- `connections.json` - saved connections, settings and optional query history. A master password
  encrypts the connections and their history.
- `updates/` - packages downloaded when automatic updates are enabled.
- `known_hosts` - SSH host keys trusted on first connection. Delete a line to accept a server's new key.
- `sample.sqlite` - the sample database, created on first launch.

Passwords, SSH passwords, key passphrases, tokens and connection URIs that carry credentials are
stored in the operating system's credential store (Windows Credential Manager, macOS Keychain or
the Secret Service), one entry per connection. When no credential store is available,
Tabula keeps them in the file and warns you in the connection dialog and under
**Settings → Storage**. Secrets longer than one entry allows, such as AWS session tokens, are split
across several entries. On macOS and Linux `connections.json` is readable by your user only. If it
cannot be read, Tabula moves it aside as `connections.unreadable.json` rather than overwrite it.

### Master password

**Settings → Security → Set master password** encrypts every saved connection (names, hosts,
users, passwords and tokens) inside `connections.json`, and the credential store is no longer
used. App settings stay readable. A random data key encrypts the connections with AES-256-GCM, and
that key is stored twice: once under a key derived from your password (Argon2id, 64 MiB, 3
passes) and once under a recovery key, 160 random bits shown when you set the password.

- Tabula opens on a lock screen and asks for the password. **Lock now** locks at once, and it can
  lock itself after 5, 15, 30 or 60 idle minutes. Locking closes every open connection.
  After unlocking in the same session, you can recover query drafts and review grid edits
  without replaying writes. Save SQL files before exiting to keep them across restarts.
- **Forgot password?** opens it with the recovery key; you then choose a new password and get a
  new recovery key.
- Changing the password keeps the recovery key. **New recovery key…**, a reset through the
  recovery key, or removing the password and setting it again all replace it.
- Without the password or the recovery key the connections cannot be decrypted. **Delete
  connections and start over** clears them and keeps the encrypted file as
  `connections.locked-backup.json`.
- **Remove…** turns encryption off and moves passwords and tokens back to the credential store.

The installer puts the program in `%LOCALAPPDATA%\Programs\Tabula` (or `Program Files` for an
all-users install). Uninstalling removes the program but keeps the data folder and saved
credentials, so a reinstall picks up where you left off.

<br />

## Project layout

<details>
<summary><b>Source tree</b></summary>
<br />

```text
src/
  main.rs        app state, commands, shortcuts
  layout.rs      sidebar and content card
  views.rs       welcome page, table grid and structure, query editor
  dialogs.rs     connection editor (engine picker, URL import), finder
  settings.rs    settings window, master password forms, lock screen
  widgets.rs     buttons, badges, modals, window chrome
  motion.rs      easing, hover, entrance and crossfade helpers
  grid.rs        the data grid and its edit buffer
  editor.rs      syntax highlighting, cached per frame
  workspace.rs   one open connection: tabs, paging, commits
  driver.rs      engine metadata, quoting, paging SQL, URL parsing, worker thread
  engines/       one file per engine, behind the Engine trait; ssh.rs holds the SSH tunnel
  store.rs       saved connections, settings and the credential store
  lock.rs        master password and recovery key encryption (Argon2id, AES-256-GCM)
  theme.rs       palette, type and spacing
assets/          app icon, engine logos, fonts
docs/            README screenshots
```

To add an engine, add a `Driver` variant with its metadata in `driver.rs`, then add a file in
`src/engines/` that implements `Engine` (`version`, `run`, `tables`, `table_info`, and optionally
`browse` and `apply`).

</details>

<br />

---

<div align="center">
<sub>
Released under the <a href="LICENSE">MIT License</a>.
<br />
Engine logos from <a href="https://techicons.dev">techicons.dev</a> by IcePanel, <a href="https://www.tech-stack-icons.com">tech-stack-icons.com</a> (MIT), the <a href="https://cloud.google.com/icons">Google Cloud icon library</a> (BigQuery) and <a href="https://www.cockroachlabs.com">cockroachlabs.com</a> (CockroachDB); each is a trademark of its owner and identifies that engine only. Vertica has no published mark, so it shows a monogram.
<br />
Fonts: <a href="https://github.com/rsms/inter">Inter</a> and <a href="https://github.com/floriankarsten/space-grotesk">Space Grotesk</a>, SIL Open Font License 1.1 (see <code>assets/fonts/LICENSES.txt</code>).
</sub>
</div>
