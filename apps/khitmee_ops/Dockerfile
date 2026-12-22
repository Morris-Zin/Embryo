ARG ERPNEXT_IMAGE=frappe/erpnext:v16.60.0

FROM ${ERPNEXT_IMAGE}

USER root
COPY --chown=1000:0 . /home/frappe/frappe-bench/apps/khitmee_ops

USER frappe
RUN /home/frappe/frappe-bench/env/bin/pip install --no-cache-dir --no-deps /home/frappe/frappe-bench/apps/khitmee_ops \
    && ln -sfn /home/frappe/frappe-bench/apps/khitmee_ops/khitmee_ops/public /home/frappe/frappe-bench/assets/khitmee_ops
