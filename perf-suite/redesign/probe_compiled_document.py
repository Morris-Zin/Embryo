"""Run both compiled document routines in the isolated cashier worker."""

from probe_compiled_fields import create_application as compiled_fields_application


def create_application():
    return compiled_fields_application(enable_get=True)
