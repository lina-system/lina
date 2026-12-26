//! Who may do what in a database: its roles, every grant and every row-level security rule. A dump holds the grants but
//! not the roles, and `pg_restore` into a cluster without them ends with tables nobody can read (lina#470).

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use super::storage_tool::{ident, literal};
use crate::Error;

#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub struct Role {
    name: String,
    superuser: bool,
    create_db: bool,
    create_role: bool,
    login: bool,
    replication: bool,
    bypass_rls: bool,
    /// Whether it inherits from its groups. Before PostgreSQL 16 this is the INHERIT option of its memberships.
    #[serde(default = "inherits")]
    inherit: bool,
    member_of: Vec<String>,
}

/// What a role is made with unless it is told otherwise.
fn inherits() -> bool {
    true
}

/// A membership of a role in a group, with what all its grantors together gave.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub struct Membership {
    role: String,
    group: String,
    admin: bool,
    inherit: bool,
    set: bool,
}

impl Membership {
    fn line(&self) -> String {
        format!(
            "membership of {} in {} admin={} inherit={} set={}",
            self.role, self.group, self.admin, self.inherit, self.set
        )
    }
}

#[derive(Deserialize, Serialize)]
pub struct Rights {
    pub roles: Vec<Role>,
    /// One line for each owner, grant and rule, as [`HELD`] words it.
    pub held: Vec<String>,
    /// `None` in a set of an earlier version, which kept no options.
    #[serde(default)]
    pub members: Option<Vec<Membership>>,
    owner: String,
    grants: Vec<Grant>,
    settings: Vec<Setting>,
}

impl Rights {
    /// What a restore compares: [`Self::held`], and with `members` each membership.
    pub fn lines(&self, members: bool) -> Vec<String> {
        let members = self.members.iter().flatten().filter(|_| members);
        let members = members.map(Membership::line);
        self.held.iter().cloned().chain(members).collect()
    }
}

/// One grant on the database itself, which its dump does not restore under another name.
#[derive(Deserialize, Serialize)]
struct Grant {
    /// `None` for everybody.
    to: Option<String>,
    privilege: String,
    grantable: bool,
}

/// A default setting of a role, of the database or of a role in the database.
#[derive(Deserialize, Serialize)]
struct Setting {
    role: Option<String>,
    in_database: bool,
    name: String,
    value: String,
}

/// Objects, their owner and grants, with the built-in grants of an object that names none spelled out. What an
/// extension brings is the extension's own.
const OBJECTS: &str = "WITH RECURSIVE objects AS (
        SELECT 'schema ' || quote_ident(n.nspname) AS name, n.nspowner AS owner, coalesce(n.nspacl, acldefault('n', n.nspowner)) AS acl,
            'pg_namespace'::regclass AS class, n.oid FROM pg_namespace n WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
        UNION ALL
        SELECT 'relation ' || format('%I.%I', n.nspname, c.relname), c.relowner,
            coalesce(c.relacl, acldefault(CASE c.relkind WHEN 'S' THEN 's'::\"char\" ELSE 'r'::\"char\" END, c.relowner)), 'pg_class'::regclass, c.oid
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f') AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
        UNION ALL
        SELECT 'column ' || format('%I.%I.%I', n.nspname, c.relname, a.attname), c.relowner, a.attacl, 'pg_class'::regclass, c.oid
            FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE a.attacl IS NOT NULL AND NOT a.attisdropped AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
        UNION ALL
        SELECT 'function ' || format('%I.%I(%s)', n.nspname, p.proname, pg_get_function_identity_arguments(p.oid)), p.proowner,
            coalesce(p.proacl, acldefault('f', p.proowner)), 'pg_proc'::regclass, p.oid
            FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
        UNION ALL
        SELECT 'default ' || coalesce(n.nspname, '-') || ' ' || d.defaclobjtype::text, d.defaclrole, d.defaclacl, 'pg_default_acl'::regclass, d.oid
            FROM pg_default_acl d LEFT JOIN pg_namespace n ON n.oid = d.defaclnamespace
        UNION ALL
        SELECT 'database', d.datdba, coalesce(d.datacl, acldefault('d', d.datdba)), 'pg_database'::regclass, d.oid
            FROM pg_database d WHERE d.datname = current_database()
    ), own AS (
        SELECT * FROM objects o WHERE NOT EXISTS (SELECT FROM pg_depend e
            WHERE e.classid = o.class AND e.objid = o.oid AND e.deptype = 'e')
    ), grants AS (
        SELECT o.name, g.grantee, g.privilege_type, g.is_grantable FROM own o, LATERAL aclexplode(o.acl) AS g
    ), named AS (
        SELECT owner AS oid FROM own UNION SELECT grantee FROM grants UNION SELECT unnest(polroles) FROM pg_policy
        UNION SELECT m.roleid FROM pg_auth_members m JOIN named n ON n.oid = m.member
    )";
const HELD: &str = "SELECT name || ' owner ' || owner::regrole AS line FROM own
    UNION SELECT name || ' ' || CASE grantee WHEN 0 THEN 'PUBLIC' ELSE grantee::regrole::text END || ' ' || privilege_type
        || CASE WHEN is_grantable THEN ' grantable' ELSE '' END FROM grants
    UNION SELECT format('rows %I.%I enabled=%s forced=%s', n.nspname, c.relname, c.relrowsecurity, c.relforcerowsecurity)
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relrowsecurity OR c.relforcerowsecurity
    UNION SELECT format('rule %I.%I %I %s %s %s using (%s) check (%s)', schemaname, tablename, policyname, permissive, cmd,
        (SELECT string_agg(r, ',' ORDER BY r) FROM unnest(roles) AS r), qual, with_check) FROM pg_policies
    ORDER BY 1";
const ROLES: &str = "SELECT r.rolname::text, r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolcanlogin, r.rolreplication, r.rolbypassrls, r.rolinherit,
        ARRAY(SELECT g.rolname::text FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid WHERE m.member = r.oid ORDER BY 1)
    FROM pg_roles r WHERE r.oid IN (SELECT oid FROM named) AND r.rolname !~ '^pg_'
    ORDER BY 1";
/// PostgreSQL has INHERIT and SET for each membership since version 16. Before, the role says whether it inherits, and a
/// member can always take the group's place.
const MEMBERS: &str = "SELECT u.rolname::text, g.rolname::text, bool_or(m.admin_option),
        bool_or(coalesce((to_jsonb(m) ->> 'inherit_option')::boolean, u.rolinherit)),
        bool_or(coalesce((to_jsonb(m) ->> 'set_option')::boolean, true))
    FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles u ON u.oid = m.member
    WHERE u.oid IN (SELECT oid FROM named) AND u.rolname !~ '^pg_'
    GROUP BY 1, 2 ORDER BY 1, 2";
/// The settings that hold a list of names, which PostgreSQL stores quoted already.
const LISTS: [&str; 4] = [
    "local_preload_libraries",
    "search_path",
    "session_preload_libraries",
    "temp_tablespaces",
];
const OWNER: &str =
    "SELECT pg_get_userbyid(datdba)::text FROM pg_database WHERE datname = current_database()";
const GRANTS: &str = "SELECT CASE grantee WHEN 0 THEN NULL ELSE pg_get_userbyid(grantee)::text END, privilege_type, is_grantable
    FROM grants WHERE name = 'database' ORDER BY 1, 2";
const SETTINGS: &str = "SELECT r.rolname::text, s.setdatabase <> 0, split_part(c, '=', 1), substr(c, strpos(c, '=') + 1)
    FROM pg_db_role_setting s LEFT JOIN pg_roles r ON r.oid = s.setrole, LATERAL unnest(s.setconfig) AS c
    WHERE (s.setdatabase = 0 OR s.setdatabase = (SELECT oid FROM pg_database WHERE datname = current_database()))
        AND (s.setrole = 0 OR s.setrole IN (SELECT oid FROM named))
    ORDER BY 1, 2, 3";
/// Whether a membership has INHERIT and SET of its own.
const EACH: &str = "SELECT current_setting('server_version_num')::int >= 160000";
const MEMBER: &str = "SELECT FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles u ON u.oid = m.member
    WHERE g.rolname = $1 AND u.rolname = $2 LIMIT 1";
const ROLE: &str =
    "SELECT rolsuper, rolcanlogin, rolbypassrls, rolcreaterole FROM pg_roles WHERE rolname = $1";

/// Reads the rights of the connected database. Names come out whole, whatever the search path is.
pub async fn read(client: &impl GenericClient) -> Result<Rights, Error> {
    let held = client.query(&format!("{OBJECTS} {HELD}"), &[]).await?;
    let roles = client.query(&format!("{OBJECTS} {ROLES}"), &[]).await?;
    let members = client.query(&format!("{OBJECTS} {MEMBERS}"), &[]).await?;
    let grants = client.query(&format!("{OBJECTS} {GRANTS}"), &[]).await?;
    let settings = client.query(&format!("{OBJECTS} {SETTINGS}"), &[]).await?;
    Ok(Rights {
        roles: roles
            .iter()
            .map(|r| Role {
                name: r.get(0),
                superuser: r.get(1),
                create_db: r.get(2),
                create_role: r.get(3),
                login: r.get(4),
                replication: r.get(5),
                bypass_rls: r.get(6),
                inherit: r.get(7),
                member_of: r.get(8),
            })
            .collect(),
        held: held.iter().map(|r| r.get(0)).collect(),
        members: Some(
            members
                .iter()
                .map(|r| Membership {
                    role: r.get(0),
                    group: r.get(1),
                    admin: r.get(2),
                    inherit: r.get(3),
                    set: r.get(4),
                })
                .collect(),
        ),
        owner: client.query_one(OWNER, &[]).await?.get(0),
        grants: grants
            .iter()
            .map(|r| Grant {
                to: r.get(0),
                privilege: r.get(1),
                grantable: r.get(2),
            })
            .collect(),
        settings: settings
            .iter()
            .map(|r| Setting {
                role: r.get(0),
                in_database: r.get(1),
                name: r.get(2),
                value: r.get(3),
            })
            .collect(),
    })
}

/// Makes the roles this cluster lacks before the dump that names them is restored. `login` is the role that gets a
/// password, and its password. A role that is there already keeps its password, and must have the same powers.
pub async fn ensure(
    client: &impl GenericClient,
    rights: &Rights,
    login: (&str, &str),
) -> Result<(), Error> {
    for role in &rights.roles {
        if let Some(is) = client.query_opt(ROLE, &[&role.name]).await? {
            let powers = (is.get(0), is.get(1), is.get(2), is.get(3));
            let had = (
                role.superuser,
                role.login,
                role.bypass_rls,
                role.create_role,
            );
            if powers != had {
                return Err(Error::Storage(format!(
                    "the role {} of this cluster has other powers than in the set, nothing was restored",
                    role.name
                )));
            }
            continue;
        }
        let mut sql = format!("CREATE ROLE {}", ident(&role.name));
        for (has, power) in [
            (role.superuser, "SUPERUSER"),
            (role.create_db, "CREATEDB"),
            (role.create_role, "CREATEROLE"),
            (role.login, "LOGIN"),
            (role.replication, "REPLICATION"),
            (role.bypass_rls, "BYPASSRLS"),
            (role.inherit, "INHERIT"),
        ] {
            sql += if has { " " } else { " NO" };
            sql += power;
        }
        if role.name == login.0 {
            sql += &format!(" PASSWORD {}", literal(login.1));
        }
        client.batch_execute(&sql).await?;
    }
    let Some(members) = &rights.members else {
        for role in &rights.roles {
            for group in &role.member_of {
                let sql = format!("GRANT {} TO {}", ident(group), ident(&role.name));
                client.batch_execute(&sql).await?;
            }
        }
        return Ok(());
    };
    let each: bool = client.query_one(EACH, &[]).await?.get(0);
    for m in members {
        // One that is there already stays as it is, like a role, and the comparison refuses it when it differs. Since
        // version 16 a GRANT would change its options.
        if client
            .query_opt(MEMBER, &[&m.group, &m.role])
            .await?
            .is_some()
        {
            continue;
        }
        let options = match (each, m.admin) {
            (true, _) => format!(
                " WITH ADMIN {}, INHERIT {}, SET {}",
                m.admin, m.inherit, m.set
            ),
            (false, true) => " WITH ADMIN OPTION".to_owned(),
            (false, false) => String::new(),
        };
        let sql = format!("GRANT {} TO {}{options}", ident(&m.group), ident(&m.role));
        client.batch_execute(&sql).await?;
    }
    Ok(())
}

/// Gives `database` the owner, the grants and the settings of the one in the set, and the roles their settings.
pub async fn apply(
    client: &impl GenericClient,
    database: &str,
    rights: &Rights,
) -> Result<(), Error> {
    let (database, owner) = (ident(database), ident(&rights.owner));
    let mut sql = format!(
        "ALTER DATABASE {database} OWNER TO {owner}; REVOKE ALL ON DATABASE {database} FROM PUBLIC, {owner};"
    );
    for grant in &rights.grants {
        let to = grant.to.as_deref().map_or("PUBLIC".to_owned(), ident);
        let option = if grant.grantable {
            " WITH GRANT OPTION"
        } else {
            ""
        };
        sql += &format!(
            "GRANT {} ON DATABASE {database} TO {to}{option};",
            grant.privilege
        );
    }
    client.batch_execute(&sql).await?;
    for setting in &rights.settings {
        let of = match (&setting.role, setting.in_database) {
            (Some(role), true) => format!("ROLE {} IN DATABASE {database}", ident(role)),
            (Some(role), false) => format!("ROLE {}", ident(role)),
            (None, true) => format!("DATABASE {database}"),
            (None, false) => "ROLE ALL".to_owned(),
        };
        let name = setting.name.split('.').map(ident).collect::<Vec<_>>();
        let (name, value) = (name.join("."), literal(&setting.value));
        let sql = if LISTS.contains(&setting.name.as_str()) {
            // A literal would become one name. `FROM CURRENT` takes the list as it is.
            format!(
                "BEGIN; SELECT set_config({}, {value}, true); ALTER {of} SET {name} FROM CURRENT; COMMIT;",
                literal(&setting.name)
            )
        } else {
            format!("ALTER {of} SET {name} TO {value}")
        };
        client.batch_execute(&sql).await?;
    }
    Ok(())
}
