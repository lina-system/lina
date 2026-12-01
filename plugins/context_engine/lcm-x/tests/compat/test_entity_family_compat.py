"""Entity and memory schema families."""

from hermes_lcm import db_bootstrap as db
from hermes_lcm.schema_families import COMPAT_REGISTRY


def test_entity_registry():
    for name, prefix in (("entity", "lcm_entit"), ("memory", "lcm_memory_")):
        family = COMPAT_REGISTRY[name]
        assert family.prefix == prefix and family.marker == "entity_memory_v1"
        assert family.oldest_reader == "v0.25.0-rc1"
        assert family.removal_version is None
        assert family.tables == tuple(table for table in db._ENTITY_TABLE_COLUMNS if table.startswith(prefix))
        assert family.indexes == tuple(index for index in db._ENTITY_INDEX_SHAPES if index.startswith("idx_" + prefix))
        assert prefix in db._PRESERVED_FEATURE_FAMILIES
        assert not any(row["prefix"] == prefix for row in db._INTERIM_FEATURE_FAMILIES)
        assert db._family_verifier(prefix) is db.verify_entity_schema
