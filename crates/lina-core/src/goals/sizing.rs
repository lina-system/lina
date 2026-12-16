use super::TaskNeeds;
use crate::store::{StoreError, Transaction};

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
