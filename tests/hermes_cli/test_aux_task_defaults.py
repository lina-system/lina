"""``config set auxiliary.<task>.model`` recognizes the auxiliary tasks the code calls but the config
schema used to leave out (#760); the auxiliary client reads the value that was set."""

import os
from unittest.mock import patch

import pytest

from hermes_cli.config import set_config_value

FIXED_TASKS = ("side_question", "kanban_estimator", "extraction", "assertion_extraction",
               "evidence_selector", "selective_evidence_selector")


@pytest.fixture(autouse=True)
def hermes_home(tmp_path):
    (tmp_path / ".env").touch()
    with patch.dict(os.environ, {"HERMES_HOME": str(tmp_path)}):
        yield tmp_path


@pytest.mark.parametrize("task", FIXED_TASKS)
def test_config_set_model_of_a_called_task_raises_no_notice_and_reaches_the_client(task, capsys):
    set_config_value(f"auxiliary.{task}.model", "some-model")
    out = capsys.readouterr()
    assert "not a recognized config key" not in out.out + out.err

    from agent.auxiliary_task_config import _get_auxiliary_task_config
    assert _get_auxiliary_task_config(task)["model"] == "some-model"
