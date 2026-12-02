"""Desktop app verification pack: native app measured against web Desk as oracle."""

from verify.kernel.registry import Registry
from verify.packs.desktop import laws as _laws
from verify.packs.desktop.worlds import (
	FakeCrawlerCoverageGapWorld,
	FakeDataRegressionWorld,
	FakeDesktopPairWorld,
	FakeE2EMatrixRedCellWorld,
	FakeIdleRegressionWorld,
	FakeNavMismatchWorld,
	FakeNavUnsupportedWorld,
	FakePerfRegressionWorld,
	FakeRouteRegressionWorld,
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
	registry.register_world("desktop.live", LiveDesktopPairWorld)
	_laws.register(registry)
