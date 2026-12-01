from tests.test_host_uid_shadow import _state_db, _engine, _bindings, _m, PAD


def test_late_uid_replay_binds(tmp_path):
    _state_db(tmp_path, [('S', None, None)])
    engine = _engine(tmp_path)
    try:
        row = _m('user', 'synthetic late' + PAD, 10.0)
        engine.ingest([row])
        engine.ingest([{**row, 'message_uid': 'late-uid'}])
        assert [(b[1], b[3]) for b in _bindings(engine)] == [('late-uid', 'canonical')]
    finally:
        engine.shutdown()


def test_late_uid_refuses_existing_binding_and_ambiguous_rows(tmp_path):
    _state_db(tmp_path, [('S', None, None)])
    engine = _engine(tmp_path)
    try:
        row = _m('user', 'synthetic late' + PAD, 10.0)
        engine.ingest([row])
        stored = engine._store.get_session_messages('S')[0]['store_id']
        lineage = engine._host_uid_lineage_key()[0]
        engine._store.add_host_uid_bindings(lineage, [(stored, 'prior', 'canonical', 'test')])
        engine.ingest([{**row, 'message_uid': 'late'}])
        assert not any(b[1] == 'late' and b[3] == 'canonical' for b in _bindings(engine))
    finally:
        engine.shutdown()


def test_late_uid_refuses_duplicate_occurrences(tmp_path):
    _state_db(tmp_path, [('S', None, None)])
    engine = _engine(tmp_path)
    try:
        row = _m('user', 'synthetic duplicate' + PAD, 10.0)
        engine.ingest([row])
        engine._store.append('S', row, conversation_id='conv')
        engine.ingest([{**row, 'message_uid': 'late'}])
        assert not _bindings(engine)
    finally:
        engine.shutdown()


def test_late_uid_refuses_changed_bytes(tmp_path):
    _state_db(tmp_path, [('S', None, None)])
    engine = _engine(tmp_path)
    try:
        row = _m('user', 'synthetic original' + PAD, 10.0)
        engine.ingest([row])
        sid = engine._store.get_session_messages('S')[0]['store_id']
        engine._store._conn.execute('UPDATE messages SET content=? WHERE store_id=?', ('synthetic altered', sid))
        engine._store._conn.commit()
        engine.ingest([{**row, 'message_uid': 'late'}])
        assert not _bindings(engine)
    finally:
        engine.shutdown()


def test_late_uid_compaction_has_no_unpaired_rows(tmp_path, monkeypatch):
    import json
    import hermes_lcm.engine as module
    from hermes_lcm.tools import lcm_status

    monkeypatch.setattr(module, 'summarize_with_escalation', lambda **kwargs: ('Synthetic summary.', 1))
    _state_db(tmp_path, [('S', None, None)])
    engine = _engine(tmp_path)
    try:
        first = _m('user', 'synthetic first ' + 'word ' * 500, 10.0)
        others = [_m('assistant', f'synthetic {i} ' + 'word ' * 500, 11.0 + i, f'uid-{i}') for i in range(6)]
        # One UID-less later occurrence appears before the user at compaction.
        # The legacy positional fallback advances past the user's stored row;
        # a canonical late UID identifies it independently of view order.
        others[0].pop('message_uid')
        engine.ingest([first, *others])
        stamped = [{**first, 'message_uid': 'late-uid'}, *others]
        engine.ingest(stamped)
        # A later host view may omit the source timestamp; the UID must still pair it.
        view = [others[0], {k: v for k, v in stamped[0].items() if k != 'timestamp'}, *others[1:]]
        engine.compress(view, current_tokens=100000, force=True)
        audit = json.loads(lcm_status({}, engine=engine))['uid_coverage']
        assert audit['context_shrank'] is True
        assert audit['unpaired_count'] == 0, audit
        assert audit['unpaired'] == []
        assert len(audit['paired_store_ids']) == 7
    finally:
        engine.shutdown()
