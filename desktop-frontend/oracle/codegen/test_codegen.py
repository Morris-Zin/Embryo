import tempfile
import unittest
from pathlib import Path

from generate import (
    ADJUSTMENTS,
    CHROME,
    FIELDS,
    GENERATED,
    chrome_state,
    component_name,
    generate,
    palette,
    shadow,
    sources,
    style,
)
from preview import preview_source
from score import composite_surface, coordinate_search, multi_start_coordinate_search
from spec import HERE, STATES, THEMES, color, geometry, pixels, radius, read_json


class NormalizationTests(unittest.TestCase):
    def test_lengths_colors_and_geometry(self):
        self.assertEqual(pixels("12.1875px"), 12.19)
        self.assertEqual(pixels("-0.001px"), 0)
        self.assertIsNone(pixels("normal"))
        self.assertEqual(geometry({"y": 0, "x": 5.123, "height": 29.8125, "width": 99.25}),
                         [5.12, 0, 99.25, 29.81])
        self.assertEqual(radius("50% 2px", 40, 80), [20, 2])
        self.assertEqual(color("rgb(3, 16, 255)"), "#0310ff")
        self.assertEqual(color("rgba(255, 128, 0, 0.5)"), "#ff800080")
        self.assertEqual(color("transparent"), "#00000000")
        with self.assertRaises(ValueError):
            pixels("NaNpx")
        with self.assertRaises(ValueError):
            pixels("2rem")

    def test_shadow_and_ancestor_alpha_are_preserved(self):
        self.assertEqual(shadow("rgba(0, 0, 0, 0.5) 0px 2px 4px 1px"), ("#00000080", 0, 2, 4, 1))
        self.assertEqual(shadow("rgba(0, 0, 0, 0.5) 0px 2px 4px 1px inset"), ("#00000000", 0, 0, 0, 0))
        self.assertEqual(composite_surface(["#ff000080", "#000000"], "#ffffff"), [128, 0, 0])


class GenerationTests(unittest.TestCase):
    def test_inventory_includes_every_theme_and_preview_component(self):
        source = preview_source()
        for theme in THEMES:
            spec = read_json(HERE / "specs" / f"{theme}.json")
            self.assertEqual(set(spec["components"]), {*FIELDS, *CHROME})
            for name, states in spec["components"].items():
                self.assertIn(component_name(name) + " {", source)
                self.assertLessEqual(set(states), set(STATES))
                for sample in states.values():
                    self.assertNotIn("preview", sample)
                    self.assertNotIn("screenshot", sample)
                    self.assertGreater(sample["box"]["rect"][2], 0)

    def test_generation_reproducible_and_matches_checked_in_golden(self):
        tuning = HERE / "tuning.json"
        with tempfile.TemporaryDirectory() as temp:
            scratch = Path(temp)
            generate(HERE / "specs", scratch, tuning if tuning.exists() else None)
            for filename in ("desk_controls.slint", "desk_chrome.slint", "desk_tokens.slint"):
                self.assertEqual((scratch / filename).read_bytes(), (GENERATED / filename).read_bytes(), filename)

    def test_generation_is_independent_of_input_key_order(self):
        specs = {theme: read_json(HERE / "specs" / f"{theme}.json") for theme in THEMES}
        reversed_specs = {
            theme: {**spec, "components": dict(reversed(list(spec["components"].items())))}
            for theme, spec in specs.items()
        }
        self.assertEqual(sources(specs), sources(reversed_specs))
        with self.assertRaisesRegex(ValueError, "outside bounds"):
            sources(specs, {"light": {"data/default": {"left": 3}}})

    def test_chrome_paints_the_measured_bottom_border_on_its_own_edge(self):
        spec = read_json(HERE / "specs" / "light.json")
        sample = spec["components"]["list-row"]["default"]
        row = style(sample, palette(spec), "list-row")
        self.assertEqual(row["stroke-width"], 0)
        self.assertEqual(row["bottom-rule-width"], 1)
        self.assertEqual((row["top"], row["bottom"]), (0, 1))

    def test_sidebar_item_reserves_the_sampled_fill_for_selection(self):
        spec = read_json(HERE / "specs" / "dark.json")
        tokens = palette(spec)
        sample = spec["components"]["sidebar-item"]["default"]
        row = style(sample, tokens, "sidebar-item")
        self.assertEqual(chrome_state(row, "sidebar-item", "default", tokens, True)["fill"], "#00000000")
        self.assertEqual(chrome_state(row, "sidebar-item", "checked", tokens, False)["fill"], row["fill"])


class SearchTests(unittest.TestCase):
    def test_search_preserves_best_score_and_bounds(self):
        visits = []

        def measure(values):
            visits.append(values)
            error = abs(2 - values["left"]) + abs(-1 - values["top"]) + abs(4 - values["radius"])
            return {"meanSsim": 1 - error / 100, "meanAbsoluteChannelDelta": error}

        start = dict.fromkeys(ADJUSTMENTS, 0)
        best, result = coordinate_search(measure, start, 3)
        self.assertEqual(best, {**start, "left": 2, "top": -1, "radius": 2})
        self.assertGreater(result["meanSsim"], measure(start)["meanSsim"])
        self.assertTrue(all(abs(candidate[key]) <= bound for candidate in visits for key, bound in ADJUSTMENTS.items()))

    def test_multi_start_search_reaches_fractional_font_metrics(self):
        def measure(values):
            error = abs(0.1 - values["line-height"]) + abs(0.2 - values["letter-spacing"])
            return {"meanSsim": 1 - error, "meanAbsoluteChannelDelta": error}

        start = dict.fromkeys(ADJUSTMENTS, 0)
        best, result = multi_start_coordinate_search(
            measure, start, 4, ({"line-height": 0.05},), ("line-height", "letter-spacing"))
        self.assertAlmostEqual(best["line-height"], 0.1)
        self.assertAlmostEqual(best["letter-spacing"], 0.2)
        self.assertAlmostEqual(result["meanSsim"], 1)


if __name__ == "__main__":
    unittest.main()
