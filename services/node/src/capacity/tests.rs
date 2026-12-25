use super::*;
use crate::test_support::TempDir;
use sha2::{Digest, Sha256};
use std::fs;

struct Reading(Option<u64>, Option<u64>);

impl Host for Reading {
    fn available(&self) -> Option<u64> {
        self.0
    }
    fn disk(&self, _: &[Charge]) -> io::Result<(disk::Held, u64)> {
        Ok((
            disk::Held {
                _record: None,
                _lock: disk::UnlockOnDrop(File::open("/dev/null")?),
            },
            self.1.ok_or(io::ErrorKind::NotFound)?,
        ))
    }
}

fn charge() -> Charge {
    Charge {
        task: Uuid::new_v4(),
        baseline: 0,
        gpu: None,
        samples: Arc::default(),
        size: Reservation {
            memory_mib: 4096,
            limit_mib: 8192,
            parallelism: 2.5,
            disk_mib: 4,
        },
    }
}

#[test]
fn host_reserves_only_reduce_the_budget_and_missing_readings_close_admission() {
    let mut facts = crate::read_facts(2, 1, true, true, false);
    facts.memory = 32768;
    facts.cpus = 16;
    facts.gpus = vec![crate::Gpu {
        index: 1,
        memory: 8192,
        vendor: None,
    }];
    let policy = Policy {
        extra_mib: 2048,
        role_mib: 1024,
        ..Policy::default()
    };
    let charges = [charge()];
    let read = |memory| policy.report(&Reading(Some(memory), Some(64000)), &facts, &charges);
    let initial = read(32768);
    assert_eq!(initial.avail_memory_mib, 15360);
    assert_eq!(initial.avail_cpus, 7.5);
    assert_eq!(read(12288).avail_memory_mib, 6144);
    let temp = TempDir::new("live-samples");
    let path = temp.path().join("samples");
    fs::write(&path, "2147483648 0 1000\n").unwrap();
    charges[0].samples.set(File::open(&path).unwrap()).unwrap();
    assert_eq!(read(12288).avail_memory_mib, 8192);
    fs::write(path, "2147483648 0 1000\n5368709120 0 2000\n").unwrap();
    assert_eq!(read(12288).unrealized_memory_mib, 0);
    for sample in [
        Reading(None, Some(65536)),
        Reading(Some(32768), None),
        Reading(Some(32768), Some(0)),
    ] {
        let closed = policy.report(&sample, &facts, &charges);
        assert_eq!(closed.pressure, Pressure::Backpressure);
        assert_eq!((closed.avail_memory_mib, closed.avail_cpus), (0, 0.0));
        assert!(closed.free_gpus.is_empty());
        assert_eq!(
            closed.disk_mib, sample.1,
            "a failed reading is not a full disk"
        );
    }
}

#[test]
fn service_user_gpu_and_extra_reserves_only_reduce_the_physical_budget() {
    let mut facts = crate::read_facts(1, 1, true, true, false);
    facts.memory = 32768;
    facts.gpus = vec![crate::Gpu {
        index: 0,
        memory: 12288,
        vendor: None,
    }];
    let mut input = serde_json::to_value(Policy::default()).unwrap();
    input.as_object_mut().unwrap().remove("extra_reserve_mib");
    for (extra, expected) in [
        (None, 11264),
        (Some(0), 11264),
        (Some(1024), 10240),
        (Some(65536), 0),
    ] {
        if let Some(n) = extra {
            input["extra_reserve_mib"] = serde_json::json!(n);
        }
        let mut policy: Policy = serde_json::from_value(input.clone()).unwrap();
        policy.role_mib = 5120 + 2048;
        let report = policy.report(&Reading(Some(32768), Some(65536)), &facts, &[]);
        assert_eq!(report.avail_memory_mib, expected);
        assert_eq!(facts.memory, 32768);
        assert_eq!(
            policy
                .report(&Reading(Some(4096), Some(65536)), &facts, &[])
                .avail_memory_mib,
            expected.min(2048)
        );
    }
}

#[test]
fn a_small_gpu_node_keeps_one_cpu_until_a_build_uses_it() {
    let mut facts = crate::read_facts(2, 1, true, true, false);
    facts.cpus = 3;
    facts.memory = 32768;
    facts.gpus = vec![crate::Gpu {
        index: 0,
        memory: facts.memory,
        vendor: Some(lina_core::nodes::GpuVendor::Apple),
    }];
    let host = Reading(Some(facts.memory), Some(65536));
    for host_cpus in [2, 0] {
        let policy = Policy {
            host_cpus,
            ..Policy::default()
        };
        assert_eq!(policy.report(&host, &facts, &[]).avail_cpus, 1.0);
        assert_eq!(policy.report(&host, &facts, &[charge()]).avail_cpus, 0.0);
    }
}

#[test]
fn gpu_host_share_only_charges_the_excess_to_build_capacity() {
    let mut facts = crate::read_facts(2, 1, true, true, false);
    facts.memory = 32768;
    facts.cpus = 16;
    facts.gpus = vec![crate::Gpu {
        index: 0,
        memory: 8192,
        vendor: None,
    }];
    let mut held = charge();
    held.gpu = Some(0);
    held.size.memory_mib = 12288;
    let policy = Policy::default();
    let read = Reading(Some(32768), Some(65536));
    let idle = policy.report(&read, &facts, &[]);
    let active = policy.report(&read, &facts, &[held]);
    assert_eq!(idle.avail_memory_mib - active.avail_memory_mib, 4096);
    assert_eq!(active.avail_cpus, idle.avail_cpus);
    assert_eq!(active.build_runs, 0);
}

#[test]
fn idle_workspaces_make_room_for_the_next_claim_and_pending_growth() {
    let dir = TempDir::new("idle-budget");
    let volume = WorkVolume {
        folder: dir.path(),
        limit: disk::bytes(50),
        floor: 0,
    };
    let make_task = |id: Uuid, gib| {
        let path = dir.path().join("tasks").join(id.to_string());
        fs::create_dir_all(&path).unwrap();
        File::create(path.join("output"))
            .unwrap()
            .set_len(disk::bytes(gib))
            .unwrap();
        path
    };
    let idle = make_task(Uuid::new_v4(), 40);
    // Keep the managed-budget check independent of how much free space TMPDIR happens to have.
    assert!(volume.disk_with(&[], || Ok(disk::bytes(100))).unwrap().1 >= 16 * 1024);
    assert!(!idle.exists());

    let mut running = charge();
    running.size.disk_mib = 4 * 1024;
    let active = make_task(running.task, 1);
    let cache = make_task(Uuid::new_v4(), 33);
    // Exactly 16 GiB remains before accounting for the outstanding 3 GiB.
    let held = [running];
    assert!(volume.disk_with(&held, || Ok(disk::bytes(100))).unwrap().1 >= 16 * 1024);
    assert!(!cache.exists());
    assert!(active.join("output").exists());
}

#[test]
fn in_flight_download_closes_admission_until_its_bytes_are_visible() {
    let dir = TempDir::new("pending-download");
    let volume = WorkVolume {
        folder: dir.path(),
        limit: 8 * MIB,
        floor: 0,
    };
    let downloads = disk::downloads(dir.path()).unwrap();
    downloads.lock().unwrap();
    let blocked = volume.disk(&[]);
    assert_eq!(blocked.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let files = dir.path().join("files");
    fs::create_dir_all(&files).unwrap();
    File::create(files.join("a".repeat(64)))
        .unwrap()
        .set_len(3 * MIB)
        .unwrap();
    downloads.unlock().unwrap();
    assert_eq!(volume.disk(&[]).unwrap().1, 5);
}

#[test]
fn physical_floor_reclaims_idle_space_even_with_a_large_managed_budget() {
    let dir = TempDir::new("physical-floor");
    let tasks = dir.path().join("tasks");
    let idle = tasks.join(Uuid::new_v4().to_string());
    fs::create_dir_all(&idle).unwrap();
    // A sparse file counts against the folder budget without consuming 20 GiB.
    File::create(idle.join("output"))
        .unwrap()
        .set_len(disk::bytes(20))
        .unwrap();
    let fs = rustix::fs::statvfs(&tasks).unwrap();
    let available = fs.f_bavail.saturating_mul(fs.f_frsize) / MIB;
    let volume = WorkVolume {
        folder: dir.path(),
        limit: disk::bytes(50),
        floor: available.saturating_sub(10 * 1024),
    };
    let (_, free) = volume.disk(&[]).unwrap();
    assert!(
        !idle.exists(),
        "physical floor left the idle workspace in place"
    );
    // Eviction of sparse bytes must never be mistaken for physical free space.
    assert!(free < WORKSPACE_MIB);
}

#[test]
fn competing_extractions_cannot_spend_the_same_disk_and_growth_is_charged_once() {
    let dir = TempDir::new("extraction");
    let volume = WorkVolume {
        folder: dir.path(),
        limit: 6 * MIB,
        floor: 0,
    };
    let (first, second) = (charge(), charge());
    let (gate, space) = volume.disk(&[]).unwrap();
    assert_eq!(space, 6);
    std::thread::scope(|s| {
        let contender = s.spawn(|| volume.disk(&[]));
        let busy = contender.join().unwrap().unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
        assert!(busy.to_string().contains("by disk capacity check (pid"));
    });
    let held = [first];
    drop(gate);
    let extract = |c: &Charge, byte: u8| {
        let path = dir
            .path()
            .join("tasks")
            .join(c.task.to_string())
            .join("work");
        fs::create_dir_all(&path).unwrap();
        let payload = vec![byte; 2 * 1024 * 1024];
        let source = dir.path().join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("payload"), &payload).unwrap();
        let archive = dir.path().join("layer.tar.gz");
        let tar = || std::process::Command::new("tar");
        assert!(
            tar()
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(source)
                .arg("payload")
                .status()
                .unwrap()
                .success()
        );
        assert!(
            tar()
                .arg("-xzf")
                .arg(archive)
                .arg("-C")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            Sha256::digest(fs::read(path.join("payload")).unwrap()),
            Sha256::digest(payload)
        );
    };
    assert!(volume.disk(&held).unwrap().1 < second.size.disk_mib);
    extract(&held[0], 1);
    assert_eq!(volume.disk(&held).unwrap().1, 2);
    for _ in 0..2 {
        assert_eq!(volume.disk(&[]).unwrap().1, second.size.disk_mib);
    }
    extract(&second, 2);
    assert_eq!(volume.disk(&[]).unwrap().1, 2);
}
