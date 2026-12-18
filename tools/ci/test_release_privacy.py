"""Offline CI wiring for release binary and tracked-tree privacy guards.

Run with python -I -B tools/ci/test_release_privacy.py or via unittest discover.
"""
import importlib.util
import unittest
from pathlib import Path


_SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "test_release_privacy.py"
_SPEC = importlib.util.spec_from_file_location("_scripts_test_release_privacy", _SCRIPT)
_MODULE = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_MODULE)

ReleasePrivacyTests = _MODULE.ReleasePrivacyTests
PersonalPathGuardTests = _MODULE.PersonalPathGuardTests


if __name__ == "__main__":
    unittest.main()
