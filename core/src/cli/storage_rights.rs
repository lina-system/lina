//! Who may do what in a database: its roles, every grant and every row-level security rule. A dump holds the grants but
//! not the roles, and `pg_restore` into a cluster without them ends with tables nobody can read (lina#470).

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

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
    member_of: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Rights {
    pub roles: Vec<Role>,
    /// One line for each owner, grant and rule, as [`HELD`] words it.
    pub held: Vec<String>,
}

/// Objects, their owner and grants, with the built-in grants of an object that names none spelled out. What an
/// extension brings is the extension's own.
const OBJECTS: &str = "WITH objects AS (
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
    ), own AS (
        SELECT * FROM objects o WHERE NOT EXISTS (SELECT FROM pg_depend e
            WHERE e.classid = o.class AND e.objid = o.oid AND e.deptype = 'e')
    ), grants AS (
        SELECT o.name, g.grantee, g.privilege_type, g.is_grantable FROM own o, LATERAL aclexplode(o.acl) AS g
    )";
const HELD: &str = "SELECT name || ' owner ' || owner::regrole AS line FROM own
    UNION SELECT name || ' ' || CASE grantee WHEN 0 THEN 'PUBLIC' ELSE grantee::regrole::text END || ' ' || privilege_type
        || CASE WHEN is_grantable THEN ' grantable' ELSE '' END FROM grants
    UNION SELECT format('rows %I.%I enabled=%s forced=%s', n.nspname, c.relname, c.relrowsecurity, c.relforcerowsecurity)
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relrowsecurity OR c.relforcerowsecurity
    UNION SELECT format('rule %I.%I %I %s %s %s using (%s) check (%s)', schemaname, tablename, policyname, permissive, cmd,
        (SELECT string_agg(r, ',' ORDER BY r) FROM unnest(roles) AS r), qual, with_check) FROM pg_policies
    ORDER BY 1";
const ROLES: &str = "SELECT r.rolname::text, r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolcanlogin, r.rolreplication, r.rolbypassrls,
        ARRAY(SELECT g.rolname::text FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid WHERE m.member = r.oid ORDER BY 1)
    FROM pg_roles r WHERE r.oid IN (SELECT owner FROM own UNION SELECT grantee FROM grants) AND r.rolname !~ '^pg_'
    ORDER BY 1";
const ROLE: &str =
    "SELECT rolsuper, rolcanlogin, rolbypassrls, rolcreaterole FROM pg_roles WHERE rolname = $1";

/// Reads the rights of the connected database. Names come out whole, whatever the search path is.
pub async fn read(client: &impl GenericClient) -> Result<Rights, Error> {
    let held = client.query(&format!("{OBJECTS} {HELD}"), &[]).await?;
    let roles = client.query(&format!("{OBJECTS} {ROLES}"), &[]).await?;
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
                member_of: r.get(7),
            })
            .collect(),
        held: held.iter().map(|r| r.get(0)).collect(),
    })
}

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Makes the roles this cluster lacks before the dump that names them is restored. `login` is the role that gets a
/// password, and its password. A role that is there already keeps its password, and must have the same powers.
pub async fn ensure(
    client: &impl GenericClient,
    roles: &[Role],
    login: (&str, &str),
) -> Result<(), Error> {
    for role in roles {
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
        ] {
            sql += if has { " " } else { " NO" };
            sql += power;
        }
        if role.name == login.0 {
            sql += &format!(" PASSWORD '{}'", login.1.replace('\'', "''"));
        }
        client.batch_execute(&sql).await?;
    }
    for role in roles {
        for group in &role.member_of {
            let sql = format!("GRANT {} TO {}", ident(group), ident(&role.name));
            client.batch_execute(&sql).await?;
        }
    }
    Ok(())
}
