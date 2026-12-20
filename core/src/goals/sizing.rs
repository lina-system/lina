use super::TaskNeeds;
use crate::store::{StoreError, Transaction};

pub mod capacity;

/// Use the same class before placement and after execution. Only command dispatchers
/// contribute a second word: an ordinary argument can be a path or a credential.
pub fn class_of(tool: &str, brief: &str) -> String {
    if tool != super::node_tools::SHELL {
        return tool.to_owned();
    }
    let identifier = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    };
    let Some((program, args)) = crate::permissions::policy::command::inner_command(brief) else {
        return tool.to_owned();
    };
    if !identifier(&program) || program.len() > 256 {
        return tool.to_owned();
    }
    if matches!(
        program.as_str(),
        "cargo"
            | "git"
            | "go"
            | "npm"
            | "pnpm"
            | "yarn"
            | "bun"
            | "uv"
            | "docker"
            | "podman"
            | "make"
    ) && let Some(subcommand) = args.first()
        && identifier(subcommand)
        && program.len() + 1 + subcommand.len() <= 256
    {
        return format!("{program} {subcommand}");
    }
    program
}

#[derive(Debug, PartialEq)]
pub struct Estimate {
    pub memory_mib: Option<u64>,
    pub parallelism: f64,
}

pub async fn estimate(
    tx: &Transaction<'_>,
    class_key: &str,
    needs: &TaskNeeds,
) -> Result<Estimate, StoreError> {
    let recent = "SELECT percentile_disc(0.95) WITHIN GROUP (ORDER BY peak_anon_mib),
                         percentile_cont(0.5) WITHIN GROUP (ORDER BY cpu_secs / wall_secs)
                  FROM (SELECT peak_anon_mib, cpu_secs, wall_secs FROM goals.run_usage
                        WHERE class_key = $1 ORDER BY finished_at DESC, run_id LIMIT 100) samples
                  HAVING count(*) >= 20";
    let Some(row) = tx.query_opt(recent, &[&class_key]).await? else {
        return Ok(Estimate {
            memory_mib: needs.joined.memory,
            parallelism: 4.0,
        });
    };
    let peak = row.get::<_, i32>(0) as u64;
    Ok(Estimate {
        memory_mib: Some((peak * 5).div_ceil(4 * 512) * 512),
        parallelism: row.get(1),
    })
}

#[cfg(test)]
mod tests {
    use super::class_of;

    #[test]
    fn class_of_uses_the_wrapped_command_without_arguments() {
        for command in [
            "sh -c 'cargo test -p x'",
            "/bin/bash -lc 'cargo test --workspace'",
            "env -u OLD KEY=value cargo test",
            "timeout -k 5 30s cargo test",
            "nice -n 10 cargo test",
            "time -p cargo test",
            "env A=b timeout 1m nice bash -lc 'time /bin/cargo test -p x'",
        ] {
            assert_eq!(class_of("shell", command), "cargo test", "{command}");
        }
        assert_eq!(class_of("shell", "echo confidential"), "echo");
        assert_eq!(class_of("shell", "sh -c"), "shell");
        assert_eq!(class_of("lina-engine", "cargo test"), "lina-engine");
    }
}
