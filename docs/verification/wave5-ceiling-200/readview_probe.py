#!/usr/bin/env python3
"""Test whether an INSERT inside a REPEATABLE READ transaction fixes the InnoDB
consistent-read snapshot in MariaDB. Runs inside the backend container (pymysql).
"""
import pymysql
import sys

password, db = sys.argv[1], sys.argv[2]

def conn(auto):
    return pymysql.connect(host="db", user="root", password=password, database=db,
                           autocommit=auto, connect_timeout=5)

setup = conn(True)
cur = setup.cursor()
cur.execute("CREATE TABLE IF NOT EXISTS `tabW5Probe` (`name` varchar(40) PRIMARY KEY, `val` int) ENGINE=InnoDB")
cur.execute("DELETE FROM `tabW5Probe`")
setup.close()

results = {}

# Case 1: transaction performs an INSERT before its first consistent SELECT.
a = conn(False)
ca = a.cursor()
ca.execute("INSERT INTO `tabW5Probe` (`name`, `val`) VALUES ('a-row', 1)")
b = conn(True)
cb = b.cursor()
cb.execute("INSERT INTO `tabW5Probe` (`name`, `val`) VALUES ('b-row', 2)")
ca.execute("SELECT COUNT(*) FROM `tabW5Probe` WHERE `name` = 'b-row'")
results["insert_then_select_sees_later_commit"] = ca.fetchone()[0]
a.rollback()
a.close()

# Case 2: control - transaction does nothing before its first consistent SELECT.
c = conn(False)
cc = c.cursor()
cc.execute("SELECT 1")
cb.execute("INSERT INTO `tabW5Probe` (`name`, `val`) VALUES ('c-row', 3)")
cc.execute("SELECT COUNT(*) FROM `tabW5Probe` WHERE `name` = 'c-row'")
results["idle_then_select_sees_later_commit"] = cc.fetchone()[0]
c.rollback()
c.close()

# Case 3: transaction performs a locking read (FOR UPDATE) first, then a consistent select.
d = conn(False)
cd = d.cursor()
cb.execute("INSERT INTO `tabW5Probe` (`name`, `val`) VALUES ('d-target', 4)")
cd.execute("SELECT `val` FROM `tabW5Probe` WHERE `name` = 'b-row' FOR UPDATE")
cb.execute("INSERT INTO `tabW5Probe` (`name`, `val`) VALUES ('d-row', 5)")
cd.execute("SELECT COUNT(*) FROM `tabW5Probe` WHERE `name` = 'd-row'")
results["locking_read_then_select_sees_later_commit"] = cd.fetchone()[0]
d.rollback()
d.close()

cb.execute("DELETE FROM `tabW5Probe`")
b.close()
for k, v in results.items():
    print(f"{k}={v}")
print("interpretation: 1 means the earlier statement did NOT fix the snapshot; 0 means it DID")
