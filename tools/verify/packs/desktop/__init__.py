"""Desktop app verification pack: native app measured against web Desk as oracle."""

from verify.kernel.registry import Registry
from verify.packs.desktop import laws as _laws
from verify.packs.desktop.visual_reference_world import register_reference_worlds
from verify.packs.desktop.worlds import (
	FakeA11yUnlabeledWorld,
	FakeA11yUnreachableWorld,
	FakeColumnsNotWrittenWorld,
	FakeCrawlerCoverageGapWorld,
	FakeDataRegressionWorld,
	FakeDesktopPairWorld,
	FakeE2EMatrixRedCellWorld,
	FakeIdleRegressionWorld,
	FakeNavMismatchWorld,
	FakeNavUnsupportedWorld,
	FakePageLengthNotWrittenWorld,
	FakePerfRegressionWorld,
	FakeRouteRegressionWorld,
	FakeUserSettingsLostWorld,
	FakeVisualRegressionWorld,
	LiveDesktopPairWorld,
)


def register(registry: Registry) -> None:
	registry.register_world("desktop.fake", FakeDesktopPairWorld)
	registry.register_world("desktop.fake.visual_regression", FakeVisualRegressionWorld)
	registry.register_world("desktop.fake.data_regression", FakeDataRegressionWorld)
	registry.register_world("desktop.fake.route_regression", FakeRouteRegressionWorld)
	registry.register_world("desktop.fake.perf_regression", FakePerfRegressionWorld)
	registry.register_world("desktop.fake.idle_regression", FakeIdleRegressionWorld)
	registry.register_world("desktop.fake.nav_mismatch", FakeNavMismatchWorld)
	registry.register_world("desktop.fake.nav_unsupported", FakeNavUnsupportedWorld)
	registry.register_world("desktop.fake.e2e_red_cell", FakeE2EMatrixRedCellWorld)
	registry.register_world("desktop.fake.crawler_gap", FakeCrawlerCoverageGapWorld)
	registry.register_world("desktop.fake.settings_lost", FakeUserSettingsLostWorld)
	registry.register_world("desktop.fake.settings_columns_not_written", FakeColumnsNotWrittenWorld)
	registry.register_world("desktop.fake.settings_page_length_not_written", FakePageLengthNotWrittenWorld)
	registry.register_world("desktop.fake.a11y_unlabeled", FakeA11yUnlabeledWorld)
	registry.register_world("desktop.fake.a11y_unreachable", FakeA11yUnreachableWorld)
	registry.register_world("desktop.live", LiveDesktopPairWorld)
	register_reference_worlds(registry)
	_laws.register(registry)
