//! One synthetic work record, with labelled sign-in values among its text, dates and amounts, reaches the core as
//! the person's words, as forwarded text, as a file read and as a command's output (lina#862). Each way, the stored
//! records and the scripted model's requests are checked apart: neither holds a sign-in value, and both keep the
//! work text and the labels.

use crate::input::talk_as;

use super::*;

/// The sign-in values of [`RECORD`], each under a label that names it: none may be stored or sent.
pub(crate) const CODES: [&str; 6] = [
    "7Q4K91",
    "58Z3T7",
    "903XK2",
    "61M8P4",
    "Tmp48Rq2x",
    "44J7W2",
];

pub(crate) const RECORD: &str = "\
Invoice INV-2026-0412 for the supplier, due 2026-12-31.
Total 1,250,000 KRW (VAT 125,000 KRW), pay by 2026-12-24 17:00.
견적 금액 3,400,000원, 납기 2027년 1월 15일, 담당 구매팀.
Booking confirmation code: KE017-R2X9, flight on 2026-12-20.
Supplier portal sign-in, OTP: 7Q4K91
구매 포털 인증번호 58Z3T7 (5분 안에 입력)
Your verification code is 903XK2. Amount due 89,000원.
{\"amount\":1250000,\"due\":\"2026-12-31\",\"otp\":\"61M8P4\"}
임시 비밀번호: Tmp48Rq2x
amount=5000&one_time_code=44J7W2&date=2026-12-31
";

/// What the record must still say after masking: its text, dates, amounts, a booking's code, and each label.
pub(crate) const WORK: &[&str] = &[
    "Invoice INV-2026-0412 for the supplier, due 2026-12-31.",
    "Total 1,250,000 KRW (VAT 125,000 KRW), pay by 2026-12-24 17:00.",
    "견적 금액 3,400,000원, 납기 2027년 1월 15일, 담당 구매팀.",
    "Booking confirmation code: KE017-R2X9, flight on 2026-12-20.",
    "Supplier portal sign-in, OTP: «redacted-secret»",
    "구매 포털 인증번호 «redacted-secret» (5분 안에 입력)",
    "Your verification code is «redacted-secret». Amount due 89,000원.",
    "1250000",
    "임시 비밀번호: «redacted-secret»",
    "amount=5000&one_time_code=«redacted-secret»&date=2026-12-31",
];

/// Every row the core keeps of a conversation, its lines and its sources, as text.
async fn stored(db: &Database) -> String {
    let tables: Vec<String> = db_col(
        db,
        "SELECT format('%I.%I', table_schema, table_name) FROM information_schema.tables \
         WHERE table_schema IN ('talk', 'memory') AND table_type = 'BASE TABLE'",
    )
    .await;
    let mut all = String::new();
    for table in tables {
        let rows: Vec<String> =
            db_col(db, &format!("SELECT to_jsonb(t)::text FROM {table} AS t")).await;
        all.push_str(&rows.join("\n"));
    }
    all
}

/// Every file the core and its engine wrote under the core's home, apart from the person's own kept files.
fn written(core: &Core) -> String {
    fn walk(folder: &Path, skip: &Path, out: &mut String) {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, Ok(kind)) = (entry.path(), entry.file_type()) else {
                continue;
            };
            if path.starts_with(skip) {
                continue;
            }
            if kind.is_dir() {
                walk(&path, skip, out);
            } else if kind.is_file()
                && let Ok(bytes) = fs::read(&path)
            {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    let mut out = String::new();
    walk(
        &core.home,
        &core.home.join(lina_core::permissions::keep::FOLDER),
        &mut out,
    );
    out
}

/// The stored records and the model's requests, each on its own: no sign-in value, and every line of work text.
async fn masked_apart(db: &Database, m: &Magpie, core: &Core, way: &str) {
    let rows = stored(db).await;
    lacks! { &rows; CODES[0], CODES[1], CODES[2], CODES[3], CODES[4], CODES[5] };
    lacks! { &written(core); CODES[0], CODES[1], CODES[2], CODES[3], CODES[4], CODES[5] };
    for work in WORK {
        assert!(rows.contains(work), "{way}: no stored row keeps {work:?}");
    }
    let sent: Vec<String> = m.requests().iter().map(|r| r.body.to_string()).collect();
    assert!(!sent.is_empty(), "{way}: the model was sent nothing");
    for body in &sent {
        lacks! { body; CODES[0], CODES[1], CODES[2], CODES[3], CODES[4], CODES[5] };
    }
    for work in WORK {
        assert!(
            sent.iter().any(|body| body.contains(work)),
            "{way}: the model was not sent {work:?}"
        );
    }
}

#[tokio::test]
async fn a_mixed_record_in_the_persons_words_keeps_its_work_text_and_masks_its_codes() {
    let (db, m, core) = start_alpha("mixed_words", rs! { says("Noted.") });
    say_ok(&core, RECORD).await;
    masked_apart(&db, &m, &core, "words").await;
}

#[tokio::test]
async fn a_mixed_record_in_forwarded_text_keeps_its_work_text_and_masks_its_codes() {
    let (db, m, core) = start_alpha("mixed_forwarded", rs! { says("Noted.") });
    let body = json!({"parts": [
        {"type": "text", "text": "File this for me."},
        {"type": "forwarded", "text": RECORD, "from": "a supplier", "date": "2026-12-14T09:00:00Z"},
    ]});
    done(&frames(
        &whole(talk_as(&core, "telegram", &body).await).await,
    ));
    masked_apart(&db, &m, &core, "forwarded").await;
}

#[tokio::test]
async fn a_mixed_record_in_a_file_read_keeps_its_work_text_and_masks_its_codes() {
    let r = rs! { rcall!("call_read", read {"path": "record.txt"}), says("Read.") };
    let (db, _wd, m, core, f) = ask_wd(
        "mixed_read",
        &[("record.txt", RECORD)],
        r,
        "Read the record.",
    )
    .await;
    done(&f);
    masked_apart(&db, &m, &core, "read").await;
}

#[tokio::test]
async fn a_mixed_record_in_a_commands_output_keeps_its_work_text_and_masks_its_codes() {
    let r = rs! { bash("call_cat", "cat record.txt"), says("Printed.") };
    let (db, _wd, m, core, f) = ask_wd(
        "mixed_output",
        &[("record.txt", RECORD)],
        r,
        "Print the record.",
    )
    .await;
    done(&f);
    masked_apart(&db, &m, &core, "output").await;
}
