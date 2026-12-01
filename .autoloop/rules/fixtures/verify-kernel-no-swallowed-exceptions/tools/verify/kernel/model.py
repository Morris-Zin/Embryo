"""Bad example: kernel defects must not be swallowed silently."""


def probe(operation):
	try:
		operation()
	except Exception:
		pass
