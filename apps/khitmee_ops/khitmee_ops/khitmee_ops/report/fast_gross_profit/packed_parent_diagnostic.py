"""Opt-in Packed Item predicate experiment for the DB15 development export."""
# no-oracle-reason: diagnostic read-view admission and counters. The registered Gross Profit reader builds the SQL.

from contextlib import contextmanager
from hashlib import sha256
from importlib.metadata import version


_MARIADB_REVISION = "bf9193a939f515e95dd8def1a5468088c91cede6"
_DATABASE = "embryo_dev_report_dense"
_CHARSET = "utf8mb4"
_FIELD_COLLATION = "utf8mb4_unicode_ci"
_CONNECTION_COLLATION = "utf8mb4_uca1400_ai_ci"
_SQL_MODE = "STRICT_TRANS_TABLES,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION"
# COERCIBILITY() returns the derivation enum from the pinned MariaDB revision.
_LITERAL_COERCIBILITY = 6
_COLUMN_COERCIBILITY = 2
_SCOPE = (
	"SELECT @@version_source_revision, DATABASE(), CONNECTION_ID(), @@in_transaction, "
	"@@SESSION.tx_isolation, @@SESSION.character_set_client, @@SESSION.character_set_connection, "
	"@@SESSION.collation_connection, @@SESSION.sql_mode, @@SESSION.eq_range_index_dive_limit, "
	"@@SESSION.query_cache_type, @@GLOBAL.query_cache_size"
)
_COLUMNS = (
	"SELECT COLUMN_NAME, DATA_TYPE, CHARACTER_SET_NAME, COLLATION_NAME, CHARACTER_MAXIMUM_LENGTH, IS_NULLABLE "
	"FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME='tabPacked Item' "
	"AND COLUMN_NAME IN ('parent', 'parent_item') ORDER BY COLUMN_NAME"
)
_FIELDS = (
	"SELECT CHARSET(parent), COLLATION(parent), COERCIBILITY(parent), "
	"CHARSET(parent_item), COLLATION(parent_item), COERCIBILITY(parent_item) FROM `tabPacked Item` LIMIT 1"
)
_LITERAL = "SELECT CHARSET(%s), COLLATION(%s), COERCIBILITY(%s)"
_COLUMN_ROWS = tuple(
	(name, "varchar", _CHARSET, _FIELD_COLLATION, 140, "YES") for name in ("parent", "parent_item")
)
_FIELD_ROW = (_CHARSET, _FIELD_COLLATION, _COLUMN_COERCIBILITY) * 2
_LITERAL_ROW = (_CHARSET, _CONNECTION_COLLATION, _LITERAL_COERCIBILITY)


def _read(connection, query, binds=None):
	with connection.cursor() as cursor:
		cursor.execute(query, binds)
		rows = cursor.fetchall()
	if connection.warning_count() != 0:
		raise ValueError("Packed Item metadata query warning")
	return rows


def _same_row(observed, expected):
	return (
		type(observed) is tuple
		and len(observed) == len(expected)
		and all(type(value) is type(reference) and value == reference
			for value, reference in zip(observed, expected, strict=True))
	)


def _session_matches(rows, connection_id):
	if len(rows) != 1 or len(rows[0]) != 12 or type(connection_id) is not int or connection_id <= 0:
		return False

	row = rows[0]
	expected = (
		_MARIADB_REVISION, _DATABASE, connection_id, 1, "REPEATABLE-READ",
		_CHARSET, _CHARSET, _CONNECTION_COLLATION,
	)
	sql_mode, dives, cache, cache_size = row[8:]
	return (
		_same_row(row[:8], expected)
		and type(sql_mode) is str and sql_mode == _SQL_MODE
		and type(dives) is int and dives == 200
		and cache in ("OFF", "ON", "DEMAND")
		and type(cache_size) is int and cache_size >= 0
		and (cache == "OFF" or cache_size == 0)
	)


class PackedParentDiagnostic:
	"""Bind a diagnostic to the authorized export's existing read snapshot."""

	def __init__(self, database):
		self.database = database
		self.connection = None
		self.connection_id = None
		self.session_scope = None
		self.factored_chunk_count = 0
		self.historical_chunk_count = 0
		self.fallback_reason = self._admit()

	def _admit(self):
		db = self.database
		if type(db).__module__ != "frappe.database.mariadb.mysqlclient" or db._conn is None or db.transaction_writes:
			return "unsupported_adapter"
		connection = db._conn
		try:
			if type(connection).__module__ != "MySQLdb.connections" or version("mysqlclient") != "2.2.7":
				return "unsupported_adapter"
			connection_id = connection.thread_id()
			scope = _read(connection, _SCOPE)
			if not _session_matches(scope, connection_id):
				return "session_scope"
			columns = _read(connection, _COLUMNS)
			if len(columns) != 2 or not all(
				_same_row(row, expected) for row, expected in zip(columns, _COLUMN_ROWS, strict=True)
			):
				return "column_scope"
			fields = _read(connection, _FIELDS)
			literals = _read(connection, _LITERAL, ("db15-parent-probe",) * 3)
			if len(fields) != 1 or not _same_row(fields[0], _FIELD_ROW):
				return "column_scope"
			if len(literals) != 1 or not _same_row(literals[0], _LITERAL_ROW):
				return "literal_scope"
			if (_read(connection, _SCOPE) != scope or db._conn is not connection
					or db.transaction_writes or connection.thread_id() != connection_id):
				return "session_changed"
		except Exception:
			return "metadata_probe_failed"

		self.connection, self.connection_id, self.session_scope = connection, connection_id, scope
		return None

	def _owns_connection(self, database):
		try:
			return (
				database is self.database and database._conn is self.connection and not database.transaction_writes
				and self.connection.thread_id() == self.connection_id
			)
		except Exception:
			return False

	def _invalidate(self, reason):
		self.connection = self.connection_id = self.session_scope = None
		self.fallback_reason = reason

	@contextmanager
	def track_writer(self):
		if self.connection is None:
			yield
			return

		try:
			from frappe.database.utils import get_query_type

			database = self.database
			bindings = vars(database)
			existing = bindings.get("execute_query")
			execute = database.execute_query
		except (ImportError, AttributeError, TypeError):
			self._invalidate("boundary_guard_unavailable")
			yield
			return

		def tracked_execute(query, values=None):
			if self.connection is not None and get_query_type(query) not in {"select", "with", "show", "explain"}:
				self._invalidate("transaction_boundary")
			return execute(query, values)

		database.execute_query = tracked_execute
		try:
			yield
		finally:
			still_tracked = bindings.get("execute_query") is tracked_execute
			if existing is None:
				bindings.pop("execute_query", None)
			else:
				database.execute_query = existing
			if self.connection is not None and not still_tracked:
				self._invalidate("boundary_guard_unavailable")
			elif self.connection is not None:
				try:
					same_scope = (
						self._owns_connection(database) and _read(self.connection, _SCOPE) == self.session_scope
					)
				except Exception:
					same_scope = False
				if not same_scope:
					self._invalidate("session_changed")

	def admit_chunk(self, database, chunk):
		if self.connection is None:
			self.historical_chunk_count += 1
			return False

		if not self._owns_connection(database):
			self._invalidate("session_changed")
			self.historical_chunk_count += 1
			return False
		if not chunk or len(chunk) > 128 or any(
			len(group) != 2 or any(type(value) is not str or not value for value in group)
			for group in chunk
		):
			self.historical_chunk_count += 1
			self.fallback_reason = self.fallback_reason or "unsupported_operands"
			return False
		self.factored_chunk_count += 1
		return True

	def receipt(self, job_name):
		return {
			"job_sha256": sha256(job_name.encode()).hexdigest(),
			"scope_admitted": self.connection is not None,
			"factored_chunk_count": self.factored_chunk_count,
			"historical_chunk_count": self.historical_chunk_count,
			"fallback_reason": self.fallback_reason,
		}
