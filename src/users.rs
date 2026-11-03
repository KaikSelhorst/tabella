//! Users and what they may do, for the "Users" tab: the queries that list them and the
//! statements that change them (`CREATE USER`, `GRANT`…). Nothing here runs anything.

use crate::dialect::Kind;

/// A login: a Postgres role, or a MySQL `'user'@'host'` account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    /// MySQL only: where the account may connect from (`%` = anywhere).
    pub host: Option<String>,
}

impl Account {
    /// As statements name it: `"name"`, or `` `user`@`host` `` (MySQL takes backticks there too,
    /// which mean the same in every SQL mode).
    pub fn sql(&self, kind: Kind) -> String {
        match &self.host {
            Some(host) if kind == Kind::MySql => {
                format!("{}@{}", kind.quote_ident(&self.name), kind.quote_ident(host))
            }
            _ => kind.quote_ident(&self.name),
        }
    }

    /// For people: `name`, or `user@host`.
    pub fn label(&self) -> String {
        match &self.host {
            Some(host) => format!("{}@{host}", self.name),
            None => self.name.clone(),
        }
    }
}

/// What the tab lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UsersView {
    #[default]
    List,
    /// What one account may do.
    Privileges(Account),
}

/// Every login and group role (Postgres) or account (MySQL); the first column(s) name it.
pub fn list_sql(kind: Kind) -> &'static str {
    match kind {
        Kind::Postgres => {
            "SELECT r.rolname AS name, r.rolcanlogin AS login, r.rolsuper AS superuser, \
             r.rolcreatedb AS create_db, r.rolcreaterole AS create_role, r.rolreplication AS replication, \
             CASE WHEN r.rolconnlimit < 0 THEN NULL ELSE r.rolconnlimit END AS connection_limit, \
             r.rolvaliduntil AS valid_until, \
             (SELECT string_agg(b.rolname, ', ' ORDER BY b.rolname) FROM pg_auth_members m \
              JOIN pg_roles b ON b.oid = m.roleid WHERE m.member = r.oid) AS member_of \
             FROM pg_roles r WHERE r.rolname !~ '^pg_' ORDER BY r.rolcanlogin DESC, r.rolname"
        }
        _ => {
            "SELECT user, host, plugin, account_locked, password_expired FROM mysql.user \
             ORDER BY user, host"
        }
    }
}

/// MySQL servers whose `mysql.user` lacks `list_sql`'s extra columns (older ones, MariaDB).
pub const MYSQL_LIST_FALLBACK: &str = "SELECT user, host FROM mysql.user ORDER BY user, host";

/// What `account` may do. Postgres: one row per object (in this database, plus the databases
/// and the roles it is a member of), with the privileges together and whether it owns it.
/// MySQL: the server's own `SHOW GRANTS`, one statement per row.
pub fn privileges_sql(kind: Kind, account: &Account) -> String {
    match kind {
        Kind::Postgres => format!(
            "WITH r AS (SELECT oid FROM pg_roles WHERE rolname = {name}) \
             SELECT kind, object, string_agg(privilege, ', ' ORDER BY privilege) AS privileges, \
             bool_or(grantable) AS with_grant_option, bool_or(owner) AS owner FROM ( \
             SELECT 'role' AS kind, quote_ident(b.rolname) AS object, 'MEMBER' AS privilege, \
             m.admin_option AS grantable, false AS owner, 0 AS ord \
             FROM r, pg_auth_members m JOIN pg_roles b ON b.oid = m.roleid WHERE m.member = r.oid \
             UNION ALL \
             SELECT 'database', quote_ident(d.datname), a.privilege_type, a.is_grantable, d.datdba = r.oid, 1 \
             FROM r, pg_database d, aclexplode(coalesce(d.datacl, acldefault('d'::\"char\", d.datdba))) a \
             WHERE a.grantee = r.oid \
             UNION ALL \
             SELECT 'schema', quote_ident(n.nspname), a.privilege_type, a.is_grantable, n.nspowner = r.oid, 2 \
             FROM r, pg_namespace n, aclexplode(coalesce(n.nspacl, acldefault('n'::\"char\", n.nspowner))) a \
             WHERE a.grantee = r.oid AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' \
             UNION ALL \
             SELECT CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' \
             WHEN 'S' THEN 'sequence' WHEN 'f' THEN 'foreign table' ELSE 'table' END, \
             quote_ident(n.nspname) || '.' || quote_ident(c.relname), a.privilege_type, a.is_grantable, \
             c.relowner = r.oid, 3 \
             FROM r, pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, \
             aclexplode(coalesce(c.relacl, acldefault((CASE WHEN c.relkind = 'S' THEN 's' ELSE 'r' END)::\"char\", c.relowner))) a \
             WHERE a.grantee = r.oid AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f') \
             AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' \
             ) p GROUP BY ord, kind, object ORDER BY ord, object",
            name = kind.quote_str(&account.name)
        ),
        _ => format!("SHOW GRANTS FOR {}", account.sql(kind)),
    }
}

/// A password as the statement carries it. Postgres gets a SCRAM verifier made here, as
/// psql's `\password` does: the server (and its log) never sees the password itself.
pub enum Password<'a> {
    /// What to send.
    Real(&'a str),
    /// A stand-in, for showing the statement.
    Masked,
}

impl Password<'_> {
    fn literal(&self, kind: Kind) -> Result<String, String> {
        match (self, kind) {
            (Password::Masked, _) => Ok("'••••••'".into()),
            (Password::Real(p), Kind::Postgres) => {
                Ok(kind.quote_str(&postgres_protocol::password::scram_sha_256(p.as_bytes())))
            }
            // `IDENTIFIED BY` takes a plain string, whose backslashes read differently under
            // NO_BACKSLASH_ESCAPES: there's no way to write one that reads the same either way.
            (Password::Real(p), _) if p.contains('\\') => {
                Err("MySQL can't be sent a password with a backslash safely: pick another one".into())
            }
            (Password::Real(p), _) => Ok(kind.quote_str(p)),
        }
    }
}

/// The "New user" form.
#[derive(Clone, Debug, Default)]
pub struct NewUser {
    pub name: String,
    /// MySQL: where it may connect from.
    pub host: String,
    pub password: String,
    /// The password typed again, to catch a typo.
    pub confirm: String,
    /// Postgres: a role that can log in (else a group to grant to others).
    pub login: bool,
    pub superuser: bool,
    pub create_db: bool,
    pub create_role: bool,
}

impl NewUser {
    pub fn new() -> Self {
        Self {
            host: "%".into(),
            login: true,
            ..Default::default()
        }
    }

    pub fn account(&self, kind: Kind) -> Account {
        Account {
            name: self.name.trim().to_owned(),
            host: (kind == Kind::MySql).then(|| self.host.trim().to_owned()),
        }
    }
}

pub fn create_user(kind: Kind, u: &NewUser, password: Password) -> Result<String, String> {
    let account = u.account(kind);
    let with_password = !u.password.is_empty();
    let pw = if with_password {
        Some(password.literal(kind)?)
    } else {
        None
    };
    Ok(match kind {
        Kind::Postgres => {
            let mut sql = format!(
                "CREATE ROLE {} WITH {}",
                account.sql(kind),
                if u.login { "LOGIN" } else { "NOLOGIN" }
            );
            for (on, word) in [
                (u.superuser, "SUPERUSER"),
                (u.create_db, "CREATEDB"),
                (u.create_role, "CREATEROLE"),
            ] {
                if on {
                    sql.push(' ');
                    sql.push_str(word);
                }
            }
            if let Some(pw) = pw {
                sql.push_str(" PASSWORD ");
                sql.push_str(&pw);
            }
            sql
        }
        _ => match pw {
            Some(pw) => format!("CREATE USER {} IDENTIFIED BY {pw}", account.sql(kind)),
            None => format!("CREATE USER {}", account.sql(kind)),
        },
    })
}

pub fn set_password(kind: Kind, account: &Account, password: Password) -> Result<String, String> {
    let pw = password.literal(kind)?;
    Ok(match kind {
        Kind::Postgres => format!("ALTER ROLE {} PASSWORD {pw}", account.sql(kind)),
        _ => format!("ALTER USER {} IDENTIFIED BY {pw}", account.sql(kind)),
    })
}

pub fn drop_user(kind: Kind, account: &Account) -> String {
    match kind {
        Kind::Postgres => format!("DROP ROLE {}", account.sql(kind)),
        _ => format!("DROP USER {}", account.sql(kind)),
    }
}

/// Where a grant applies.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// MySQL: every database (`*.*`).
    Server,
    Database(String),
    /// Postgres: the schema itself (USAGE lets a role see inside it).
    Schema(String),
    /// Postgres: every table and view in the schema, now (and later, with `GrantSpec::future`).
    AllTables(String),
    /// `(schema, table)`; in MySQL the schema is the database.
    Table(String, String),
}

/// The privileges a scope offers, most used first.
pub fn privilege_choices(kind: Kind, scope: &Scope) -> &'static [&'static str] {
    const PG_TABLE: &[&str] = &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
    ];
    const MY_TABLE: &[&str] = &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "CREATE",
        "ALTER",
        "DROP",
        "INDEX",
        "REFERENCES",
        "TRIGGER",
        "CREATE VIEW",
        "SHOW VIEW",
    ];
    const MY_DATABASE: &[&str] = &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "CREATE",
        "ALTER",
        "DROP",
        "INDEX",
        "REFERENCES",
        "TRIGGER",
        "CREATE VIEW",
        "SHOW VIEW",
        "EXECUTE",
        "CREATE ROUTINE",
        "ALTER ROUTINE",
        "CREATE TEMPORARY TABLES",
        "LOCK TABLES",
        "EVENT",
    ];
    match (kind, scope) {
        (Kind::Postgres, Scope::Database(_)) => &["CONNECT", "CREATE", "TEMPORARY"],
        (Kind::Postgres, Scope::Schema(_)) => &["USAGE", "CREATE"],
        (Kind::Postgres, _) => PG_TABLE,
        (_, Scope::Table(..)) => MY_TABLE,
        _ => MY_DATABASE,
    }
}

/// The "Grant" form.
#[derive(Clone, Debug, PartialEq)]
pub struct GrantSpec {
    pub scope: Scope,
    /// Empty means every privilege the scope has (`ALL PRIVILEGES`).
    pub privileges: Vec<&'static str>,
    pub grant_option: bool,
    /// Postgres, `AllTables`: also the tables created from now on (by the user running this).
    pub future: bool,
}

/// The statements for `spec`, in order. Postgres' "all tables" also lets the role into the
/// schema, and with INSERT use its sequences (serial columns need them).
pub fn grant(kind: Kind, account: &Account, spec: &GrantSpec) -> Vec<String> {
    let to = account.sql(kind);
    let privs = if spec.privileges.is_empty() {
        "ALL PRIVILEGES".to_string()
    } else {
        spec.privileges.join(", ")
    };
    let option = if spec.grant_option {
        " WITH GRANT OPTION"
    } else {
        ""
    };
    let q = |s: &str| kind.quote_ident(s);
    match (kind, &spec.scope) {
        (Kind::Postgres, Scope::AllTables(schema)) => {
            let mut out = vec![
                format!("GRANT USAGE ON SCHEMA {} TO {to}", q(schema)),
                format!(
                    "GRANT {privs} ON ALL TABLES IN SCHEMA {} TO {to}{option}",
                    q(schema)
                ),
            ];
            let inserts = spec.privileges.is_empty() || spec.privileges.contains(&"INSERT");
            if inserts {
                out.push(format!(
                    "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA {} TO {to}",
                    q(schema)
                ));
            }
            if spec.future {
                out.push(format!(
                    "ALTER DEFAULT PRIVILEGES IN SCHEMA {} GRANT {privs} ON TABLES TO {to}{option}",
                    q(schema)
                ));
                if inserts {
                    out.push(format!(
                        "ALTER DEFAULT PRIVILEGES IN SCHEMA {} GRANT USAGE, SELECT ON SEQUENCES TO {to}",
                        q(schema)
                    ));
                }
            }
            out
        }
        (Kind::Postgres, scope) => {
            let on = match scope {
                Scope::Database(d) => format!("DATABASE {}", q(d)),
                Scope::Schema(s) => format!("SCHEMA {}", q(s)),
                Scope::Table(s, t) => format!("TABLE {}", kind.qualified(s, t)),
                Scope::Server | Scope::AllTables(_) => unreachable!("handled above or MySQL only"),
            };
            vec![format!("GRANT {privs} ON {on} TO {to}{option}")]
        }
        (_, scope) => {
            let on = match scope {
                Scope::Server => "*.*".to_string(),
                Scope::Database(d) | Scope::Schema(d) | Scope::AllTables(d) => format!("{}.*", q(d)),
                Scope::Table(d, t) => kind.qualified(d, t),
            };
            vec![format!("GRANT {privs} ON {on} TO {to}{option}")]
        }
    }
}

/// Undoes one row of the privileges list (`privileges_sql`). `None` where there's nothing to
/// take back: an owner's rights, MySQL's USAGE (the bare right to log in), or a row not read.
///
/// Postgres rows are `kind, object, privileges, …`; the object comes quoted by the server.
/// A MySQL row is a GRANT statement as `SHOW GRANTS` printed it.
pub fn revoke(kind: Kind, account: &Account, row: &[Option<&str>]) -> Option<String> {
    let from = account.sql(kind);
    match kind {
        Kind::Postgres => {
            let [Some(what), Some(object), Some(privileges), _, owner, ..] = row else {
                return None;
            };
            if owner.is_some_and(|o| o == "t" || o == "true") {
                return None;
            }
            // From the server's own list; still, only privilege names go into the statement.
            if !privileges
                .split(", ")
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_uppercase()))
            {
                return None;
            }
            let on = match *what {
                "role" => return Some(format!("REVOKE {object} FROM {from}")),
                "database" => "DATABASE",
                "schema" => "SCHEMA",
                "sequence" => "SEQUENCE",
                "table" | "view" | "materialized view" | "foreign table" => "TABLE",
                _ => return None,
            };
            Some(format!("REVOKE {privileges} ON {on} {object} FROM {from}"))
        }
        _ => {
            let line = row.first().copied().flatten()?.trim();
            let rest = line.strip_prefix("GRANT ")?;
            if rest.starts_with("USAGE ON *.* ") {
                return None;
            }
            let rest = rest
                .strip_suffix(" WITH GRANT OPTION")
                .or_else(|| rest.strip_suffix(" WITH ADMIN OPTION"))
                .unwrap_or(rest);
            let (what, _) = rest.rsplit_once(" TO ")?;
            Some(format!("REVOKE {what} FROM {from}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg(name: &str) -> Account {
        Account {
            name: name.into(),
            host: None,
        }
    }

    fn my(name: &str, host: &str) -> Account {
        Account {
            name: name.into(),
            host: Some(host.into()),
        }
    }

    #[test]
    fn accounts_are_quoted() {
        assert_eq!(pg(r#"we"ird"#).sql(Kind::Postgres), r#""we""ird""#);
        assert_eq!(my("app`x", "%").sql(Kind::MySql), "`app``x`@`%`");
        assert_eq!(my("app", "10.0.%").label(), "app@10.0.%");
        assert!(privileges_sql(Kind::Postgres, &pg("o'neil")).contains("rolname = 'o''neil'"));
        assert_eq!(
            privileges_sql(Kind::MySql, &my("app", "%")),
            "SHOW GRANTS FOR `app`@`%`"
        );
    }

    #[test]
    fn new_users() {
        let mut u = NewUser::new();
        u.name = "report".into();
        u.password = "s3cret".into();
        u.create_db = true;
        let sql = create_user(Kind::Postgres, &u, Password::Real("s3cret")).unwrap();
        assert!(
            sql.starts_with(r#"CREATE ROLE "report" WITH LOGIN CREATEDB PASSWORD 'SCRAM-SHA-256$4096:"#),
            "{sql}"
        );
        assert!(!sql.contains("s3cret"), "only the verifier goes to the server");
        assert_eq!(
            create_user(Kind::Postgres, &u, Password::Masked).unwrap(),
            r#"CREATE ROLE "report" WITH LOGIN CREATEDB PASSWORD '••••••'"#
        );
        u.login = false;
        u.password.clear();
        assert_eq!(
            create_user(Kind::Postgres, &u, Password::Masked).unwrap(),
            r#"CREATE ROLE "report" WITH NOLOGIN CREATEDB"#,
            "a group role, no password"
        );

        let mut u = NewUser::new();
        u.name = "app".into();
        u.password = "it's".into();
        assert_eq!(
            create_user(Kind::MySql, &u, Password::Real("it's")).unwrap(),
            "CREATE USER `app`@`%` IDENTIFIED BY 'it''s'"
        );
        assert!(create_user(Kind::MySql, &u, Password::Real(r"a\b")).is_err());
    }

    #[test]
    fn passwords_and_drops() {
        let sql = set_password(Kind::Postgres, &pg("app"), Password::Real("x")).unwrap();
        assert!(
            sql.starts_with(r#"ALTER ROLE "app" PASSWORD 'SCRAM-SHA-256$"#),
            "{sql}"
        );
        assert_eq!(
            set_password(Kind::MySql, &my("app", "localhost"), Password::Masked).unwrap(),
            "ALTER USER `app`@`localhost` IDENTIFIED BY '••••••'"
        );
        assert_eq!(drop_user(Kind::Postgres, &pg("app")), r#"DROP ROLE "app""#);
        assert_eq!(drop_user(Kind::MySql, &my("app", "%")), "DROP USER `app`@`%`");
    }

    #[test]
    fn grants() {
        let spec = |scope, privileges: &[&'static str]| GrantSpec {
            scope,
            privileges: privileges.to_vec(),
            grant_option: false,
            future: false,
        };
        assert_eq!(
            grant(
                Kind::Postgres,
                &pg("app"),
                &spec(Scope::Table("public".into(), "orders".into()), &["SELECT"])
            ),
            [r#"GRANT SELECT ON TABLE "public"."orders" TO "app""#]
        );
        let mut all = spec(Scope::AllTables("sales".into()), &["SELECT", "INSERT"]);
        all.future = true;
        assert_eq!(
            grant(Kind::Postgres, &pg("app"), &all),
            [
                r#"GRANT USAGE ON SCHEMA "sales" TO "app""#,
                r#"GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA "sales" TO "app""#,
                r#"GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA "sales" TO "app""#,
                r#"ALTER DEFAULT PRIVILEGES IN SCHEMA "sales" GRANT SELECT, INSERT ON TABLES TO "app""#,
                r#"ALTER DEFAULT PRIVILEGES IN SCHEMA "sales" GRANT USAGE, SELECT ON SEQUENCES TO "app""#,
            ]
        );
        let read = spec(Scope::AllTables("sales".into()), &["SELECT"]);
        assert_eq!(
            grant(Kind::Postgres, &pg("app"), &read).len(),
            2,
            "no sequences to read only"
        );
        let mut db = spec(Scope::Database("shop".into()), &["CONNECT"]);
        db.grant_option = true;
        assert_eq!(
            grant(Kind::Postgres, &pg("app"), &db),
            [r#"GRANT CONNECT ON DATABASE "shop" TO "app" WITH GRANT OPTION"#]
        );
        assert_eq!(
            grant(
                Kind::MySql,
                &my("app", "%"),
                &spec(Scope::Database("shop".into()), &[])
            ),
            ["GRANT ALL PRIVILEGES ON `shop`.* TO `app`@`%`"]
        );
        assert_eq!(
            grant(
                Kind::MySql,
                &my("app", "%"),
                &spec(Scope::Server, &["SELECT", "SHOW VIEW"])
            ),
            ["GRANT SELECT, SHOW VIEW ON *.* TO `app`@`%`"]
        );
        assert_eq!(
            grant(
                Kind::MySql,
                &my("app", "%"),
                &spec(Scope::Table("shop".into(), "sales".into()), &["UPDATE"])
            ),
            ["GRANT UPDATE ON `shop`.`sales` TO `app`@`%`"]
        );
    }

    #[test]
    fn revoking_a_row() {
        let app = pg("app");
        let row = |r: &[&'static str]| r.iter().map(|s| Some(*s)).collect::<Vec<_>>();
        assert_eq!(
            revoke(
                Kind::Postgres,
                &app,
                &row(&["table", r#""public"."orders""#, "INSERT, SELECT", "f", "f"])
            ),
            Some(r#"REVOKE INSERT, SELECT ON TABLE "public"."orders" FROM "app""#.into())
        );
        assert_eq!(
            revoke(
                Kind::Postgres,
                &app,
                &row(&["schema", "sales", "USAGE", "f", "f"])
            ),
            Some(r#"REVOKE USAGE ON SCHEMA sales FROM "app""#.into())
        );
        assert_eq!(
            revoke(
                Kind::Postgres,
                &app,
                &row(&["role", "readers", "MEMBER", "f", "f"])
            ),
            Some(r#"REVOKE readers FROM "app""#.into())
        );
        assert_eq!(
            revoke(Kind::Postgres, &app, &row(&["table", "t", "SELECT", "f", "t"])),
            None,
            "an owner's rights come with owning it"
        );
        assert_eq!(
            revoke(
                Kind::Postgres,
                &app,
                &row(&["table", "t", "SELECT; DROP", "f", "f"])
            ),
            None
        );

        let app = my("app", "%");
        let line = |s: &'static str| vec![Some(s)];
        assert_eq!(
            revoke(
                Kind::MySql,
                &app,
                &line("GRANT SELECT, INSERT ON `shop`.* TO `app`@`%` WITH GRANT OPTION")
            ),
            Some("REVOKE SELECT, INSERT ON `shop`.* FROM `app`@`%`".into())
        );
        assert_eq!(
            revoke(Kind::MySql, &app, &line("GRANT `readers`@`%` TO `app`@`%`")),
            Some("REVOKE `readers`@`%` FROM `app`@`%`".into())
        );
        assert_eq!(
            revoke(Kind::MySql, &app, &line("GRANT USAGE ON *.* TO `app`@`%`")),
            None
        );
    }
}
