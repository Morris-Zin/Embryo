"""Bad example: a cached pass is reused without checking which law it proves."""


def reuse_or_run(spec, tier, key, store, run):
	cached = store.get(key.digest)
	if cached is not None:
		return cached
	return run()
