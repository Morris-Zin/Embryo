"""Custom WSGI entrypoint pre-warmed before gunicorn forks workers.

The perf bench runs gunicorn with --preload so this module is imported once in
the master process. Initializing the site here is supposed to let workers
inherit an already warm connection instead of paying the cost after every fork.
"""

import os

import frappe
from frappe.app import application as frappe_application

site = os.environ.get("FRAPPE_SITE", "khitmee.local")
frappe.init(site)
frappe.connect()


def application(environ, start_response):
	return frappe_application(environ, start_response)
