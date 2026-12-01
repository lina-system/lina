"""Embedding schema findings and the embedding family registry."""

from contextlib import closing
from dataclasses import FrozenInstanceError
from pathlib import Path
import typing

import pytest

from hermes_lcm import db_bootstrap
from hermes_lcm.config import LCMConfig
from hermes_lcm.schema_families import COMPAT_REGISTRY, FINDING_KINDS, SchemaFinding
from hermes_lcm.vector_store import VectorStore
from tests.test_embedding_schema_golden import CASES, Case, schema_for


def test_embedding_schema_findings_type_hints() -> None:
    assert typing.get_type_hints(db_bootstrap.embedding_schema_findings)["return"] == list[SchemaFinding]


def test_embedding_registry(tmp_path: Path) -> None:
    assert tuple(COMPAT_REGISTRY) == ("embedding", "entity", "memory")
    family = COMPAT_REGISTRY["embedding"]
    assert family.name == "embedding" and family.prefix == "lcm_embedding"
    assert family.marker == "embeddings_v1" and family.removal_version is None
    assert family.tables == db_bootstrap._REQUIRED_EMBEDDING_TABLES
    assert family.indexes == db_bootstrap._REQUIRED_EMBEDDING_INDEXES
    assert family.oldest_reader == "v0.20.0"
    assert any(row["name"] == family.name and row["prefix"] == family.prefix
               for row in db_bootstrap._INTERIM_FEATURE_FAMILIES)
    with closing(VectorStore(tmp_path / "lcm.db", config=LCMConfig(embeddings_enabled=False))) as store:
        assert store._migration_step_present(family.marker)
    with pytest.raises(FrozenInstanceError):
        setattr(family, "marker", "changed")


@pytest.mark.parametrize("kind", ("missing object", "malformed table", "malformed constraints", "malformed index"))
def test_finding_string_round_trip(kind: str) -> None:
    assert FINDING_KINDS == ("missing object", "malformed table", "malformed constraints", "malformed index")
    finding = SchemaFinding(kind, "object")
    assert str(finding) == f"{kind}: object"
    assert SchemaFinding(*str(finding).split(": ", 1)) == finding
    assert len({finding, SchemaFinding(kind, "object")}) == 1
    with pytest.raises(FrozenInstanceError):
        setattr(finding, "name", "changed")


def test_unknown_finding_kind_rejected() -> None:
    with pytest.raises(ValueError):
        SchemaFinding("unknown", "object")


@pytest.mark.parametrize("case", [CASES[i] for i in (3, 7, 11, 12)], ids=lambda case: case[0])
def test_typed_findings(case: Case) -> None:
    with closing(schema_for(case)) as conn:
        findings = db_bootstrap.embedding_schema_findings(conn)
        assert findings and all(isinstance(finding, SchemaFinding) for finding in findings)
        assert [str(finding) for finding in findings] == list(case[3])
