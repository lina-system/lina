//! Channel records for memory. The projections join memory's own tables in the caller's statement, so both come
//! from one snapshot.

pub(crate) const ACCOUNTS: &str =
    "SELECT account_id, channel, key, name, phone, mail, read_since FROM channels.accounts";
pub(crate) const ROOMS: &str =
    "SELECT room_id, account_id, key, name, left_out FROM channels.rooms";
pub(crate) const MESSAGES: &str = "SELECT message_id, room_id, sender, ts FROM channels.messages";
pub(crate) const PASSES: &str = "SELECT channel, good_at, failed_at FROM channels.passes";
pub(crate) const SILENCES: &str = "SELECT channel, since FROM channels.silences";

/// Locks the messages `$1` that are still stored, in ascending id order. A forget takes them before `events::LOCK`.
pub(crate) const LOCK_NAMED: &str = "SELECT channels.lock_named_messages($1)";

/// The next live message for the extract refiner, in the order they were stored.
pub(crate) const EXTRACT_NEXT: &str =
    "SELECT n.message_id, 'chan:' || n.message_id, n.text, n.date, n.origin
    FROM channels.extract_next($1) AS n";
/// The next message from before its account was connected, newest first.
pub(crate) const EXTRACT_HISTORY_NEXT: &str =
    "SELECT n.message_id, 'chan:' || n.message_id, n.text, n.date, n.origin
    FROM channels.extract_history_next($1) AS n";
/// A row while the refiner still has to finish the earlier message `$1` and its text is `$2`.
pub(crate) const HISTORY_UNREAD: &str = "SELECT WHERE channels.history_unread($1, $2)";
pub(crate) const HISTORY_DONE: &str = "SELECT channels.history_done($1)";
/// The function that writes an external line drawn from one channel message.
pub(crate) const ADD_LINE: &str = "channels.add_line";
