def _fill_worker_death(required_ids, results, detail):
    completed = list(results)
    seen = {row.law_id for row in completed}
    completed.extend((law_id, detail) for law_id in required_ids if law_id not in seen)
    return completed
