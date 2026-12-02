# Desktop oracle glue

Scripts in this directory are the live capture boundary used by `tools/verify/packs/desktop`.
They are glue only: browser capture reuses the Playwright capture patterns from
`../capture_reference.mjs`, native capture reuses `../capture_native_mcp.mjs`, image comparison
reuses `../compare_screenshots.py`, and process measurement reuses `../benchmark_native.py` where
possible. They must never print or persist credential values from `khitmee.env`.
