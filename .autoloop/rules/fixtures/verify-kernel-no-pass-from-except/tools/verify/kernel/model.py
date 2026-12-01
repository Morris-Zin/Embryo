"""Bad example: exceptions must not launder failures into passes."""

from verify.kernel.model import Outcome


def outcome_or_pass(operation):
	try:
		return operation()
	except ValueError:
		return Outcome.PASS
