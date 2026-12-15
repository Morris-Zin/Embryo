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
from score import composite_surface, coordinate_search, multi_start_coordinate_search, preview_value
from spec import HERE, STATES, THEMES, color, geometry, pixels, radius, read_json
from structure_codegen import structure_components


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


def structural_box(foreground="#171717", background="#00000000"):
    return {
        "rect": [0, 0, 100, 24], "padding": [0, 4, 0, 4], "margin": [0, 0, 0, 0],
        "border": [[1, "solid", "#d0d0d0"]] * 4, "radius": [[4, 4]] * 4,
        "foreground": foreground, "background": background, "font": ["InterVariable"],
        "fontSize": 14, "fontWeight": 420, "lineHeight": 21, "letterSpacing": 0.28,
        "align": "left", "opacity": 1, "shadow": "none", "outline": [0, "none", "#000000", 0],
        "display": "flex", "position": "static", "overflow": ["visible", "visible"],
        "zIndex": "auto", "whiteSpace": "nowrap", "textOverflow": "clip", "textTransform": "none",
        "verticalAlign": "baseline", "objectFit": "fill", "size": [100, 24],
        "minSize": [0, 0], "maxSize": [None, None],
        "flex": {
            "direction": "row", "wrap": "nowrap", "justify": "start", "alignItems": "center",
            "alignContent": "normal", "gap": [0, 4], "grow": 0, "shrink": 1,
            "basis": None, "alignSelf": "auto", "order": 0,
        },
        "grid": {"columns": "none", "rows": "none", "column": "auto", "row": "auto"},
    }


def structural_sample(foreground="#171717"):
    svg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M1 1h14v14H1z" fill="#000000"/></svg>'
    return {
        "tag": "div", "className": "shell", "rect": [0, 0, 100, 24], "box": structural_box(foreground),
        "text": "", "textRect": None, "icon": None,
        "children": [
            {
                "tag": "span", "className": "caption", "rect": [4, 3, 42, 18],
                "box": {**structural_box(foreground), "border": [[0, "none", "#00000000"]] * 4},
                "text": "Hello", "textRect": [4, 3, 42, 18], "icon": None, "children": [],
            },
            {
                "tag": "svg", "className": "icon", "rect": [52, 4, 16, 16],
                "box": {**structural_box(foreground), "border": [[0, "none", "#00000000"]] * 4},
                "text": "", "textRect": None,
                "icon": {"svg": svg, "src": "", "alt": "", "usesCurrentColor": True}, "children": [],
            },
        ],
    }


class GenerationTests(unittest.TestCase):
    def test_structural_wrapper_preserves_caller_label_and_accessible_name(self):
        sample = structural_sample()
        sample["children"][0]["tag"] = "label"
        specs = {theme: {"components": {"data": {"default": {"structure": sample}}}} for theme in THEMES}
        source, _, _ = structure_components(specs, ("data",), ())
        self.assertIn("text: root.label;", source)
        self.assertIn('visible: root.label != "";', source)
        self.assertNotIn('"Hello";', source)
        self.assertIn('accessible-label: accessible-name != "" ? accessible-name : label;', source)
        self.assertIn("label: root.label;", source)
        self.assertIn("accessible-name: root.accessible-name;", source)
        self.assertIn("semantic-role: root.semantic-role;", source)

    def test_structural_generation_emits_nested_layout_text_and_icon_assets(self):
        specs = {
            theme: {"components": {"page-head": {"default": {"structure": structural_sample(
                "#f0f0f0" if theme == "dark" else "#171717")}}}}
            for theme in THEMES
        }
        source, assets, kinds = structure_components(specs, (), ("page-head",))
        self.assertEqual(kinds, ("page-head",))
        self.assertIn("HorizontalLayout {", source)
        self.assertIn("text: root.text;", source)
        self.assertIn('kind == "page-head"', source)
        self.assertIn("root.dark ?", source)
        self.assertIn('@image-url("oracle-icons/icon-', source)
        self.assertEqual(len(assets), 1)
        self.assertIn("<svg", next(iter(assets.values())))

    @staticmethod
    def input_field_sample():
        base = structural_sample()
        base["rect"] = [0, 0, 420, 55]
        base["children"] = [
            {
                "tag": "label", "className": "control-label", "rect": [0, 0, 97, 21],
                "box": {**structural_box(), "border": [[0, "none", "#00000000"]] * 4},
                "text": "Scan Barcode", "textRect": [0, 0, 97, 21], "icon": None, "children": [],
            },
            {
                "tag": "div", "className": "control-input-wrapper", "rect": [0, 27, 420, 28],
                "box": {**structural_box(), "border": [[0, "none", "#00000000"]] * 4},
                "text": "", "textRect": None, "icon": None,
                "children": [
                    {
                        "tag": "input", "className": "input-with-feedback form-control", "rect": [0, 27, 420, 28],
                        "box": {**structural_box(), "border": [[0, "none", "#00000000"]] * 4},
                        "text": "", "textRect": None, "icon": None, "children": [],
                    },
                ],
            },
        ]
        return base

    def test_structural_display_content_binds_public_text_property(self):
        specs = {theme: {"components": {"read-only": {"default": {"structure": structural_sample()}}}}
                 for theme in THEMES}
        source, _, _ = structure_components(specs, ("read-only",), ())
        self.assertIn("text: root.text;", source)
        self.assertNotIn('text: "Hello";', source)

    def test_structural_scoring_supplies_bound_node_text_for_multi_text_components(self):
        specs = {theme: read_json(HERE / "specs" / f"{theme}.json") for theme in THEMES}
        modal_specs = {theme: {"components": {"modal": specs[theme]["components"]["modal"]}} for theme in THEMES}
        source, _, kinds = structure_components(modal_specs, (), ("modal",))
        self.assertEqual(kinds, ("modal",))
        modal_component = source[
            source.index("export component DeskStructureModal"):source.index("export component DeskOracleStructure")
        ]
        self.assertEqual(modal_component.count("text: root.text;"), 1)
        self.assertIn('text: "Reference dialog";', modal_component)
        self.assertNotIn('text: "Desk preview";', modal_component)

        modal_sample = specs["light"]["components"]["modal"]["default"]
        modal_preview = {"text": "Desk preview\nReference dialog", "label": ""}
        self.assertEqual(preview_value("modal", modal_preview, modal_sample), "Desk preview")
        self.assertEqual(
            preview_value("modal", modal_preview, {**modal_sample, "structure": None}),
            "Desk preview\nReference dialog",
        )

        read_only_sample = specs["light"]["components"]["read-only"]["default"]
        read_only_preview = {
            "text": "Assigned By Full Name\nReference value\nassigned_by_full_name",
            "label": "Assigned By Full Name",
        }
        self.assertEqual(preview_value("read-only", read_only_preview, read_only_sample), "Reference value")

    def test_structural_input_shifts_up_when_caller_label_is_empty(self):
        specs = {theme: {"components": {"data": {"default": {"structure": self.input_field_sample()}}}}
                 for theme in THEMES}
        source, _, _ = structure_components(specs, ("data",), ())
        self.assertIn('root.label == "" ? 0px', source)
        self.assertIn("text: root.label;", source)

    def test_structural_children_scale_with_the_containing_surface(self):
        specs = {theme: {"components": {"data": {"default": {"structure": self.input_field_sample()}}}}
                 for theme in THEMES}
        source, _, _ = structure_components(specs, ("data",), ())
        self.assertIn("width: parent.width;", source)
        self.assertIn("parent.width *", source)
        self.assertNotIn("width: 420px;", source)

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
            for filename in ("desk_controls.slint", "desk_chrome.slint", "desk_tokens.slint",
                             "desk_structures.slint", "desk_live.slint"):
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

    def test_chrome_surface_can_suppress_sampled_decorations(self):
        chrome = (GENERATED / "desk_chrome.slint").read_text(encoding="utf-8")
        self.assertIn("in property <bool> show-decorations: true;", chrome)
        self.assertIn('if root.show-decorations && root.kind == "alert-toast" && appearance.icon-count > 0:', chrome)
        self.assertIn('if root.show-decorations && root.kind == "alert-toast" && appearance.icon-count > 1:', chrome)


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
