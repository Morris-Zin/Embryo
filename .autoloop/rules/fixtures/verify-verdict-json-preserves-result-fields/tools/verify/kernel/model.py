"""Bad example: verdict JSON drops fields required for an exact round-trip."""


def _result_to_json(result):
	return {
		"id": result.law_id,
		"outcome": result.outcome.value,
		"examples": result.examples,
	}
