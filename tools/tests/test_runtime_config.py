from __future__ import annotations

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RUNTIME_DIR = ROOT / "runtime-config"


class RuntimeConfigProdReadinessTest(unittest.TestCase):
    def test_base_compose_wires_sale_posting_queue_healthchecks_and_log_rotation(self) -> None:
        compose = (RUNTIME_DIR / "compose.yaml").read_text(encoding="utf-8")
        self.assertIn("max-size:", compose)
        self.assertIn("max-file:", compose)
        self.assertIn("bench worker --queue sale-posting,short,default", compose)
        self.assertIn("sale-posting", compose)
        self.assertIn('"workers"', compose)
        self.assertIn("khitmee_stock_lock_protocol", compose)
        self.assertIn("healthcheck:", compose)
        self.assertIn("/api/method/ping", compose)
        self.assertNotIn("Host: ${FRAPPE_SITE_NAME_HEADER:-localhost}", compose)

    def test_mariadb_enforces_acid_durability_and_pool_tuning(self) -> None:
        mariadb = (RUNTIME_DIR / "mariadb.yaml").read_text(encoding="utf-8")
        for flag in (
            "--innodb-snapshot-isolation=OFF",
            "--transaction-isolation=REPEATABLE-READ",
            "--innodb-flush-log-at-trx-commit=1",
            "--innodb-buffer-pool-size=",
            "--innodb-lock-wait-timeout=",
            "--max-connections=",
            "--max-allowed-packet=64M",
        ):
            self.assertIn(flag, mariadb)

    def test_redis_enables_queue_aof_durability_and_noeviction(self) -> None:
        redis = (RUNTIME_DIR / "redis.yaml").read_text(encoding="utf-8")
        self.assertIn("--appendonly", redis)
        self.assertIn("everysec", redis)
        self.assertIn("noeviction", redis)
        self.assertIn("allkeys-lru", redis)
        self.assertIn("redis-cli", redis)

    def test_prod_overlay_enforces_required_secrets_hooks_and_isolation(self) -> None:
        prod = (RUNTIME_DIR / "prod.yaml").read_text(encoding="utf-8")
        self.assertNotIn("khitmee-local-parity", prod)
        self.assertIn('KHITMEE_PARITY_INTERNAL_ENABLED: "0"', prod)
        self.assertIn('KHITMEE_EDGE_FASTPATH_BIN_FIRST: "0"', prod)
        self.assertIn("KHITMEE_SCHEDULER_TOKEN: ${KHITMEE_SCHEDULER_TOKEN:?", prod)
        self.assertIn("MYSQL_ROOT_PASSWORD: ${DB_PASSWORD:?", prod)
        self.assertIn("KHITMEE_REPOST_HOOK_URL:", prod)
        self.assertIn("KHITMEE_SALE_POSTING_HOOK_URL:", prod)
        self.assertIn("queue-sale-posting:", prod)
        self.assertIn("http://127.0.0.1:8088/livez", prod)
        self.assertIn("http://127.0.0.1:8089/livez", prod)
        self.assertIn("KHITMEE_DB_COUNTER_RESERVE: ${KHITMEE_DB_COUNTER_RESERVE:-1}", prod)
        self.assertIn('o: "size=4m,mode=1775,uid=999,gid=999"', prod)
        self.assertIn('o: "size=4m,mode=1770,uid=1000,gid=1000"', prod)
        self.assertIn("--log-bin=mariadb-bin", prod)
        self.assertIn("--binlog-format=ROW", prod)
        self.assertIn("--log-bin-trust-function-creators=1", prod)
        self.assertIn(
            "./nginx-prod-edge.conf.template:/templates/nginx/frappe.conf.template:ro",
            prod,
        )

        prod_nginx = (RUNTIME_DIR / "nginx-prod-edge.conf.template").read_text(encoding="utf-8")
        self.assertIn("unix:/run/khitmee-sock/edge.sock", prod_nginx)
        self.assertIn("upstream socketio-server", prod_nginx)
        self.assertIn("limit_conn rad_edge_export 4;", prod_nginx)
        self.assertIn("limit_except GET POST PUT DELETE HEAD { deny all; }", prod_nginx)
        self.assertIn("internal_scheduler", prod_nginx)
        self.assertIn("/internal/parity/", prod_nginx)

    def test_dockerfile_and_nginx_and_backup_scripts_are_hardened(self) -> None:
        dockerfile = (ROOT / "backend-rust" / "Dockerfile").read_text(encoding="utf-8")
        self.assertIn("ca-certificates", dockerfile)
        self.assertIn("HEALTHCHECK", dockerfile)
        self.assertIn("/livez", dockerfile)
        self.assertIn("chmod 0750 /run/khitmee-sock", dockerfile)

        app_dockerfile = (ROOT / "apps" / "khitmee_ops" / "Dockerfile").read_text(encoding="utf-8")
        self.assertIn("COPY --chown=1000:0 . /home/frappe/frappe-bench/apps/khitmee_ops", app_dockerfile)
        self.assertIn("pip install --no-cache-dir --no-deps", app_dockerfile)
        self.assertIn("/home/frappe/frappe-bench/assets/khitmee_ops", app_dockerfile)

        nginx = (ROOT / "perf-suite" / "docker" / "nginx-radical.conf.template").read_text(
            encoding="utf-8"
        )
        self.assertIn("zone=rad_edge_export:1m", nginx)
        self.assertIn("limit_conn rad_edge_export 4;", nginx)
        self.assertIn("internal_scheduler", nginx)
        self.assertIn("/internal/parity/", nginx)

        backup = (ROOT / "tools" / "ops" / "backup_site.sh").read_text(encoding="utf-8")
        restore = (ROOT / "tools" / "ops" / "restore_verify.sh").read_text(encoding="utf-8")
        self.assertIn("umask 077", backup)
        self.assertIn("chmod 0700", backup)
        self.assertIn("--env-file", backup)
        self.assertIn("--single-transaction", backup)
        self.assertIn("--master-data=2", backup)
        self.assertIn("sha256sum", backup)
        self.assertNotIn("/var/run/docker.sock", backup)
        self.assertIn("sha256sum -c SHA256SUMS", restore)
        self.assertNotIn("| head", restore)
        self.assertIn("awk 'NR <= 40 { print }'", restore)


if __name__ == "__main__":
    unittest.main()
