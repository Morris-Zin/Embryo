import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

from bench import (
    LANE,
    PROJECTS,
    SALE,
    Employee,
    Log,
    check,
    docker,
    item,
    quote,
    rows,
    sale,
)
from journeys import TODAY
from ledger import GL_COLS, SLE_COLS, audit, balances, invariants, snapshot

PROJECT = PROJECTS["edge"][0]


def isolated_sql():
    if not LANE:
        raise RuntimeError("Requires disposable lane")
    return [
        "docker",
        "exec",
        "-i",
        PROJECT + "-db-1",
        "sh",
        "-c",
        'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mariadb --unbuffered -uroot -BNr "$1"',
        "query",
        check("edge"),
    ]


def canary(name):
    cols = ",".join(f"`{field}`" for field in GL_COLS)
    condition = f"voucher_no={quote(name)}"
    sql = f"""START TRANSACTION;
    UPDATE `tabGL Entry` SET debit=debit+1 WHERE {condition} AND debit>0 LIMIT 1;
    SELECT json_array({cols}) FROM `tabGL Entry` WHERE {condition};
    ROLLBACK;"""
    output = subprocess.check_output(isolated_sql(), input=sql, text=True)
    dirty = {
        "GL Entry": [
            json.loads(line, parse_float=Decimal) for line in output.splitlines()
        ]
    }
    caught = invariants(dirty)
    docs = snapshot("edge", [name])
    columns = ",".join(f"`{field}`" for field in SLE_COLS)
    sql = f"""START TRANSACTION;
    UPDATE `tabStock Ledger Entry` SET actual_qty=actual_qty-1 WHERE {condition} LIMIT 1;
    SELECT json_array({columns}) FROM `tabStock Ledger Entry` WHERE {condition};
    ROLLBACK;"""
    output = subprocess.check_output(isolated_sql(), input=sql, text=True)
    docs[name]["Stock Ledger Entry"] = [
        json.loads(line, parse_float=Decimal) for line in output.splitlines()
    ]
    caught.extend(invariants(docs[name]))
    if (
        "unbalanced GL" not in caught
        or "item/SLE quantity" not in caught
        or invariants(snapshot("edge", [name])[name])
    ):
        raise ValueError("canary or rollback failed")
    return caught


def crash(service):
    container = f"{PROJECT}-{service}-1"
    label = docker(
        "inspect",
        "-f",
        '{{index .Config.Labels "com.docker.compose.project"}}',
        container,
    )
    if not LANE or label != PROJECT or service not in ("db", "khitmee-edge", "backend"):
        raise RuntimeError("Requires disposable lane")
    docker("kill", container)
    docker("start", container)
    for _ in range(120):
        if (
            service != "db"
            or docker("inspect", "-f", "{{.State.Health.Status}}", container)
            == "healthy"
        ):
            return
        time.sleep(0.5)
    raise TimeoutError(container)


def interrupt(user, payload, service, late=False):
    table = "tabKhitmee Profit Day State" if late else "tabSeries"
    query = (
        f"SELECT dirty_generation FROM `tabKhitmee Profit Day State` WHERE posting_date='{TODAY}' FOR UPDATE"
        if late
        else "SELECT current FROM tabSeries WHERE name LIKE 'ACC-SINV-2%' FOR UPDATE"
    )
    lock = subprocess.Popen(
        isolated_sql(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )
    try:
        lock.stdin.write(f"START TRANSACTION; {query};\nSELECT -1;\n")
        lock.stdin.flush()
        if int(lock.stdout.readline()) < 0:
            raise RuntimeError("missing lock target")
        with ThreadPoolExecutor(1) as pool:
            pending = pool.submit(
                user.call,
                "interrupted-" + service,
                SALE,
                payload,
                expected=(0, 500, 502, 503, 504),
            )
            for _ in range(40):
                waiting = rows(
                    "edge",
                    f"""select t.trx_rows_modified from information_schema.INNODB_LOCK_WAITS w
                  join information_schema.INNODB_LOCKS l on w.requested_lock_id=l.lock_id
                  join information_schema.INNODB_TRX t on t.trx_id=w.requesting_trx_id
                  where l.lock_table like '%{table}%'""",
                )
                if len(waiting) == 1 and (not late or int(waiting[0][0]) >= 9):
                    break
                time.sleep(0.04)
            else:
                raise RuntimeError(f"{table} contention not observed")
            crash(service)
            return {
                "status": pending.result()["status"],
                "lock": table,
                "modified": int(waiting[0][0]),
            }
    finally:
        lock.stdin.close()
        lock.wait(timeout=10)


def run(log, key):
    isolated_sql()
    user = Employee("edge", "cashier0", log)
    before = balances("edge")
    names = []
    evidence = {}

    def count():
        return int(rows("edge", "select count(*) from `tabSales Invoice`")[0][0])

    start = count()
    for service, late in (
        ("khitmee-edge", False),
        ("db", False),
        ("khitmee-edge", True),
    ):
        scenario = service + ("-precommit" if late else "")
        payload = sale(key + scenario, 1, [item("KM-00004", 2)])
        evidence[scenario] = interrupt(user, payload, service, late)
        if count() != start + len(names):
            raise ValueError("interrupted request persisted")
        for i in range(15):
            result = user.call(
                f"recover-{i}", SALE, payload, expected=(200, 500, 502, 503, 504)
            )
            if "voucher_no" in result:
                names.append(result["voucher_no"])
                break
            time.sleep(1)
        else:
            raise TimeoutError(service)
    payload = sale(key + "lost", 2, [item("KM-00005")])
    user.call("discard-response", SALE, payload)
    crash("db")
    crash("backend")
    for _ in range(15):
        result = user.call(
            "retry-after-restart", SALE, payload, expected=(200, 500, 502, 503, 504)
        )
        if "voucher_no" in result:
            names.append(result["voucher_no"])
            break
        time.sleep(1)
    expected = next(e["name"] for e in log.events if e["step"] == "discard-response")
    if names[-1] != expected or len(names) != 4 or count() != start + 4:
        raise ValueError("duplicate or lost sale")
    docs = snapshot("edge", names)
    if set(names) != docs.keys():
        raise ValueError("lost acknowledgment")
    evidence["canary"] = canary(expected)
    errors = audit("edge", before, docs)
    log.save("summary", {"names": names, "evidence": evidence, "errors": errors})
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2]))
