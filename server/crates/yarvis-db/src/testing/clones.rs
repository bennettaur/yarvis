//! A database per test, cloned from a template that already has the migrations.
//!
//! Running the migrations takes far longer than copying their result, and
//! thousands of migrated schemas in one database slow every test down as its
//! catalog grows. So the first test to need a given set of migrations builds a
//! template, and every test gets a clone, dropped when the test ends.
//!
//! All of these databases sit beside `TEST_DATABASE_URL`'s own, named
//! `yarvis_testdb_<kind>_<time>_<hex>`:
//!
//! - `build`: a template still being migrated. It is renamed once finished, so
//!   nothing can clone a half-made one.
//! - `template`: finished. The hex is a hash of what built it, so a changed
//!   migration gets a new template. It takes no connections, since Postgres
//!   can't clone a database somebody is connected to.
//! - `clone`: one test's copy.

use std::cell::RefCell;

use sha2::{Digest, Sha256};
use sqlx::postgres::PgConnection;
use sqlx::{Connection, Executor};

use super::{now_ms, test_database_url};

const PREFIX: &str = "yarvis_testdb_";

/// Held while building a template, so the tests that start together wait for
/// one rather than each building their own. Any fixed number does.
const BUILD_LOCK_KEY: i64 = 0x7961_7276_7470_6c31;

/// A template can vanish between being found and being cloned, when another
/// run drops it for its age.
const CLONE_TRIES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Build,
    Template,
    Clone,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Template => "template",
            Self::Clone => "clone",
        }
    }

    /// How old one is before a later test drops it. Tests drop their own
    /// clones and builds, so an old one belonged to a process that was killed.
    /// A template that is still wanted is simply built again.
    fn stale_after_ms(self) -> i64 {
        const HOUR: i64 = 60 * 60 * 1000;
        match self {
            Self::Build | Self::Clone => HOUR,
            Self::Template => 24 * HOUR,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Name {
    kind: Kind,
    created_ms: i64,
    hex: String,
}

impl Name {
    fn new(kind: Kind, hex: String) -> Self {
        Self {
            kind,
            created_ms: now_ms(),
            hex,
        }
    }

    fn random(kind: Kind) -> Self {
        Self::new(kind, format!("{:016x}", rand::random::<u64>()))
    }

    /// `None` for any name this module didn't make, which it never drops.
    fn parse(name: &str) -> Option<Self> {
        let mut parts = name.strip_prefix(PREFIX)?.split('_');
        let kind = parts.next()?;
        let kind = [Kind::Build, Kind::Template, Kind::Clone]
            .into_iter()
            .find(|k| k.as_str() == kind)?;
        let created_ms = parts.next()?.parse().ok()?;
        let hex = parts.next()?.to_string();
        let parsed = Self {
            kind,
            created_ms,
            hex,
        };
        let is_hex = parsed.hex.len() == 16 && parsed.hex.chars().all(|c| c.is_ascii_hexdigit());
        (is_hex && parsed.to_string() == name).then_some(parsed)
    }

    fn is_stale(&self) -> bool {
        now_ms() - self.created_ms > self.kind.stale_after_ms()
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = self.kind.as_str();
        write!(f, "{PREFIX}{kind}_{}_{}", self.created_ms, self.hex)
    }
}

/// The URL of a new database, a copy of the one `build` makes from an empty
/// database's URL. `contents` is everything that decides what `build` makes;
/// tests with the same `contents` share a template. `build` must close its
/// connections.
///
/// The database is dropped when the calling thread ends, which for a test is
/// when it passes, fails or panics. So call this from the test itself, not
/// from a thread that ends before the test does.
pub async fn cloned_database(contents: &[Vec<u8>], build: impl AsyncFn(String)) -> String {
    let hash = hash_of(contents);
    let mut admin = PgConnection::connect(&test_database_url())
        .await
        .expect("couldn't connect to TEST_DATABASE_URL");
    let clone = Name::random(Kind::Clone);
    drop_at_thread_end(&clone);
    for _ in 0..CLONE_TRIES {
        let names = databases(&mut admin).await;
        drop_stale(&mut admin, &names).await;
        let template = match find_template(names, &hash) {
            Some(template) => template,
            None => find_or_build_template(&mut admin, &hash, &build).await,
        };
        // Holds up better than the default (`WAL_LOG`) when many tests clone at
        // once: 16 at a time, a clone and its drop took half as long.
        let created = run(
            &mut admin,
            format!("CREATE DATABASE \"{clone}\" TEMPLATE \"{template}\" STRATEGY FILE_COPY"),
        )
        .await;
        match created {
            Ok(()) => {
                let _ = admin.close().await;
                return url_of(&clone);
            }
            Err(e) if is_missing_database(&e) => continue,
            Err(e) => panic!("couldn't clone the test database: {e}"),
        }
    }
    panic!("the template database kept disappearing");
}

/// Every database this module made. Only this role's, as another role's can't
/// be cloned or dropped.
async fn databases(admin: &mut PgConnection) -> Vec<Name> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database
         WHERE datname LIKE 'yarvis\\_testdb\\_%' AND pg_get_userbyid(datdba) = current_user",
    )
    .fetch_all(admin)
    .await
    .expect("couldn't list the test databases");
    names.iter().filter_map(|name| Name::parse(name)).collect()
}

/// Drops what killed runs left, and templates nobody has rebuilt for a day.
async fn drop_stale(admin: &mut PgConnection, names: &[Name]) {
    for name in names.iter().filter(|name| name.is_stale()) {
        drop_if_unused(admin, name).await;
    }
}

fn find_template(names: Vec<Name>, hash: &str) -> Option<Name> {
    names
        .into_iter()
        .filter(|name| name.kind == Kind::Template && name.hex == hash && !name.is_stale())
        .max_by_key(|name| name.created_ms)
}

/// Best effort: a database left behind only costs space. Without `FORCE`,
/// Postgres refuses to drop one that something is connected to.
async fn drop_if_unused(admin: &mut PgConnection, name: &Name) {
    let name = name.to_string();
    // Asked first because the refusal takes Postgres five seconds.
    let in_use =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = $1)")
            .bind(&name)
            .fetch_one(&mut *admin)
            .await
            .unwrap_or(true);
    if !in_use {
        let _ = run(admin, format!("DROP DATABASE IF EXISTS \"{name}\"")).await;
    }
}

async fn find_or_build_template(
    admin: &mut PgConnection,
    hash: &str,
    build: &impl AsyncFn(String),
) -> Name {
    // Released with the connection if this panics or the process dies.
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(BUILD_LOCK_KEY)
        .execute(&mut *admin)
        .await
        .unwrap();
    // Another test may have built it while this one waited.
    let names = databases(admin).await;
    let template = match find_template(names, hash) {
        Some(template) => template,
        None => {
            let building = Name::random(Kind::Build);
            drop_at_thread_end(&building);
            run(admin, format!("CREATE DATABASE \"{building}\""))
                .await
                .expect("couldn't create a test database; does the role have CREATEDB?");
            build(url_of(&building)).await;
            let template = Name::new(Kind::Template, hash.to_string());
            for sql in [
                format!("ALTER DATABASE \"{building}\" ALLOW_CONNECTIONS false"),
                format!("ALTER DATABASE \"{building}\" RENAME TO \"{template}\""),
            ] {
                run(admin, sql)
                    .await
                    .expect("couldn't finish the template database");
            }
            template
        }
    };
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(BUILD_LOCK_KEY)
        .execute(&mut *admin)
        .await
        .unwrap();
    template
}

fn hash_of(contents: &[Vec<u8>]) -> String {
    let mut hasher = Sha256::new();
    for part in contents {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Names go into SQL unescaped, so only a [`Name`] may be spliced in.
async fn run(admin: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    admin.execute(sqlx::AssertSqlSafe(sql)).await.map(drop)
}

fn is_missing_database(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "3D000")
}

/// `TEST_DATABASE_URL` with another database's name.
fn url_of(database: &Name) -> String {
    let mut url = url::Url::parse(&test_database_url()).expect("TEST_DATABASE_URL isn't a URL");
    url.set_path(&database.to_string());
    url.into()
}

struct DropAtThreadEnd(Vec<String>);

thread_local! {
    static DROP_AT_THREAD_END: RefCell<DropAtThreadEnd> = const {
        RefCell::new(DropAtThreadEnd(Vec::new()))
    };
}

/// libtest runs each test on a thread of its own and waits for that thread,
/// so this also covers a failed test, and needs nothing from the tests. A
/// name that no longer exists by then is ignored.
fn drop_at_thread_end(name: &Name) {
    DROP_AT_THREAD_END.with_borrow_mut(|names| names.0.push(name.to_string()));
}

impl Drop for DropAtThreadEnd {
    fn drop(&mut self) {
        let names = std::mem::take(&mut self.0);
        if names.is_empty() {
            return;
        }
        // On another thread, as tokio's own thread-locals may be gone here.
        let dropped = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(sqlx::Error::Io)?
                .block_on(async {
                    let mut admin = PgConnection::connect(&test_database_url()).await?;
                    for name in names {
                        // `FORCE` because a server the test started may still
                        // be connected.
                        let sql = format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)");
                        run(&mut admin, sql).await?;
                    }
                    admin.close().await
                })
        })
        .join();
        if !matches!(dropped, Ok(Ok(()))) {
            eprintln!("couldn't drop a test's database; a later run will: {dropped:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    async fn exists(name: &str) -> bool {
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)")
            .bind(name)
            .fetch_one(&mut admin)
            .await
            .unwrap()
    }

    fn database_of(url: &str) -> String {
        url.rsplit('/').next().unwrap().to_string()
    }

    /// Contents no other test shares, so the template is this test's own.
    fn unique_contents() -> Vec<Vec<u8>> {
        vec![rand::random::<u64>().to_le_bytes().to_vec()]
    }

    async fn make_table(url: String) {
        let mut db = PgConnection::connect(&url).await.unwrap();
        db.execute("CREATE TABLE made (id int)").await.unwrap();
        db.close().await.unwrap();
    }

    /// Runs `test` as libtest does: on a thread of its own, on a runtime
    /// that ends before the thread.
    fn on_a_test_thread<T: Send + 'static, F: Future<Output = T>>(
        test: impl FnOnce() -> F + Send + 'static,
    ) -> std::thread::Result<T> {
        std::thread::spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(test())).join()
    }

    async fn drop_template(contents: &[Vec<u8>]) {
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        let names = databases(&mut admin).await;
        let template = find_template(names, &hash_of(contents)).unwrap();
        run(&mut admin, format!("DROP DATABASE \"{template}\""))
            .await
            .unwrap();
    }

    #[test]
    fn only_names_made_here_are_recognized() {
        for kind in [Kind::Build, Kind::Template, Kind::Clone] {
            let name = Name::random(kind);
            assert_eq!(Name::parse(&name.to_string()), Some(name));
        }
        for other in [
            "yarvis",
            "yarvis_test",
            "yarvis_testdb_clone",
            "yarvis_testdb_clone_1",
            "yarvis_testdb_clone_1_abc",
            "yarvis_testdb_clone_x_0123456789abcdef",
            "yarvis_testdb_mine_1_0123456789abcdef",
            "yarvis_testdb_clone_1_0123456789abcdef_x",
            "yarvis_testdb_clone_+1_0123456789abcdef",
            "yarvis_testdb_clone_1_0123456789abcde\"",
            "yarvis_dbtest_db_1_01234567",
        ] {
            assert_eq!(Name::parse(other), None, "{other}");
        }
    }

    #[test]
    fn the_hash_changes_with_any_part_and_where_parts_split() {
        let of = |parts: &[&str]| {
            let parts: Vec<_> = parts.iter().map(|p| p.as_bytes().to_vec()).collect();
            hash_of(&parts)
        };
        assert_eq!(of(&["ab", "c"]), of(&["ab", "c"]));
        assert_ne!(of(&["ab", "c"]), of(&["ab", "d"]));
        assert_ne!(of(&["ab", "c"]), of(&["a", "bc"]));
    }

    #[tokio::test]
    async fn clones_made_at_once_share_one_build_but_not_their_rows() {
        let contents = unique_contents();
        let builds = AtomicUsize::new(0);
        let build = async |url| {
            builds.fetch_add(1, Ordering::Relaxed);
            make_table(url).await;
        };
        let (one, two, three) = tokio::join!(
            cloned_database(&contents, &build),
            cloned_database(&contents, &build),
            cloned_database(&contents, &build),
        );
        assert_eq!(builds.load(Ordering::Relaxed), 1);
        let mut one = PgConnection::connect(&one).await.unwrap();
        one.execute("INSERT INTO made VALUES (1)").await.unwrap();
        for other in [two, three] {
            let mut other = PgConnection::connect(&other).await.unwrap();
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM made")
                .fetch_one(&mut other)
                .await
                .unwrap();
            assert_eq!(rows, 0);
        }
        drop_template(&contents).await;
    }

    #[tokio::test]
    async fn a_clone_is_dropped_when_its_test_passes_or_panics() {
        let contents = unique_contents();
        let theirs = contents.clone();
        let passed = on_a_test_thread(|| async move {
            let url = cloned_database(&theirs, make_table).await;
            assert!(exists(&database_of(&url)).await);
            database_of(&url)
        })
        .unwrap();
        assert!(!exists(&passed).await);

        let (sender, receiver) = std::sync::mpsc::channel();
        let theirs = contents.clone();
        on_a_test_thread(|| async move {
            let url = cloned_database(&theirs, make_table).await;
            // Still open when the test panics.
            let _db = PgConnection::connect(&url).await.unwrap();
            sender.send(database_of(&url)).unwrap();
            panic!("as a failed assertion would");
        })
        .unwrap_err();
        assert!(!exists(&receiver.recv().unwrap()).await);
        drop_template(&contents).await;
    }

    #[tokio::test]
    async fn a_failed_build_leaves_no_template_and_no_database() {
        let contents = unique_contents();
        let theirs = contents.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        on_a_test_thread(|| async move {
            cloned_database(&theirs, async |url| {
                sender.send(database_of(&url)).unwrap();
                panic!("as a broken migration would");
            })
            .await
        })
        .unwrap_err();
        assert!(!exists(&receiver.recv().unwrap()).await);
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        let names = databases(&mut admin).await;
        assert_eq!(find_template(names, &hash_of(&contents)), None);
    }

    #[test]
    fn only_a_finished_and_recent_template_with_the_hash_is_cloned() {
        let hash = "0123456789abcdef";
        let named = |kind| Name::new(kind, hash.to_string());
        let find = |names| find_template(names, hash);
        assert_eq!(find(vec![named(Kind::Build), named(Kind::Clone)]), None);
        assert_eq!(find(vec![Name::random(Kind::Template)]), None);
        let old = Name {
            created_ms: 1,
            ..named(Kind::Template)
        };
        assert_eq!(find(vec![old]), None);
        assert!(find(vec![named(Kind::Template)]).is_some());
    }

    /// What `cloned_database` tries again after.
    #[tokio::test]
    async fn cloning_a_template_that_vanished_is_a_missing_database() {
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        let (clone, gone) = (Name::random(Kind::Clone), Name::random(Kind::Template));
        let sql = format!("CREATE DATABASE \"{clone}\" TEMPLATE \"{gone}\" STRATEGY FILE_COPY");
        let error = run(&mut admin, sql).await.unwrap_err();
        assert!(is_missing_database(&error), "{error}");
    }

    #[test]
    fn a_name_goes_stale_after_its_kinds_time() {
        for (kind, hours) in [(Kind::Build, 1), (Kind::Clone, 1), (Kind::Template, 24)] {
            let aged = |minutes: i64| Name {
                created_ms: now_ms() - minutes * 60 * 1000,
                ..Name::random(kind)
            };
            assert!(!aged(hours * 60 - 1).is_stale(), "{kind:?}");
            assert!(aged(hours * 60 + 1).is_stale(), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_killed_runs_clone_is_dropped_by_a_later_test() {
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        let old = Name {
            created_ms: 1,
            ..Name::random(Kind::Clone)
        }
        .to_string();
        run(&mut admin, format!("CREATE DATABASE \"{old}\""))
            .await
            .unwrap();
        let names = databases(&mut admin).await;
        drop_stale(&mut admin, &names).await;
        assert!(!exists(&old).await);
    }

    #[tokio::test]
    async fn a_database_something_is_connected_to_is_never_dropped_for_its_age() {
        let mut admin = PgConnection::connect(&test_database_url()).await.unwrap();
        // A recent name, so no other test's sweep takes it first.
        let name = Name::random(Kind::Clone);
        drop_at_thread_end(&name);
        run(&mut admin, format!("CREATE DATABASE \"{name}\""))
            .await
            .unwrap();
        let user = PgConnection::connect(&url_of(&name)).await.unwrap();
        drop_if_unused(&mut admin, &name).await;
        assert!(exists(&name.to_string()).await);
        drop(user);
    }
}
