import inspect
import unittest

import django
from django.conf import settings
from django.db import connections
from django.db.models.sql import Query

settings.configure(DATABASES={"default": {"ENGINE": "django.db.backends.sqlite3"}})
django.setup()


class CompilerAPI(unittest.TestCase):
    def test_signature(self):
        def expected(self, *, using=None, connection=None, elide_empty=True):
            pass
        self.assertEqual(inspect.signature(Query.get_compiler), inspect.signature(expected))
        for args in [("default",), (None, connections["default"]), ("default", None, False)]:
            with self.assertRaises(TypeError):
                Query(None).get_compiler(*args)

    def test_resolution(self):
        query = Query(None)
        with self.assertRaises(ValueError):
            query.get_compiler()
        conn = connections["default"]
        self.assertIs(query.get_compiler(connection=conn).connection, conn)
        sql = query.get_compiler(using="default", connection=object(), elide_empty=False)
        self.assertIs(sql.connection, conn)
        self.assertFalse(sql.elide_empty)


if __name__ == "__main__":
    unittest.main()
