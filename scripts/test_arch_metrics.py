"""Regression tests for the declared workspace dependency boundaries."""

import unittest

from arch_metrics import violations


def package(name, *targets):
    return {
        "name": f"mondrian-{name}",
        "dependencies": [{"name": f"mondrian-{target}", "kind": None} for target in targets],
    }


class DependencyTests(unittest.TestCase):
    def test_direct_boundary_wins_over_longer_path(self):
        self.assertEqual(violations([
            package("core", "shared", "ui-core"),
            package("shared", "ui-core"),
        ]), ["mondrian-core -> mondrian-ui-core"])

    def test_indirect_evaluator_has_one_stable_witness(self):
        packages = [
            package("timeline", "second", "first"),
            package("second", "effects"),
            package("first", "effects"),
        ]
        packages[2]["dependencies"][0].update(optional=True, rename="fx", target="cfg(windows)")
        expected = ["mondrian-timeline -> mondrian-first -> mondrian-effects"]
        self.assertEqual(violations(packages), expected)
        self.assertEqual(violations(reversed(packages)), expected)

    def test_helpers_and_build_tools_do_not_join_runtime_edges(self):
        shared = package("shared", "renderer", "effects")
        shared["dependencies"][0]["kind"] = "dev"
        shared["dependencies"][1]["kind"] = "build"
        self.assertEqual(violations([
            package("core", "shared"), package("timeline", "core"),
            package("renderer", "timeline", "effects"), shared,
        ]), [])

    def test_cycle_terminates_and_keeps_app_boundary_visible(self):
        self.assertEqual(violations([
            package("outer", "inner"), package("inner", "outer", "app"),
        ]), ["mondrian-inner -> mondrian-app", "mondrian-outer -> mondrian-inner -> mondrian-app"])


if __name__ == "__main__":
    unittest.main()
