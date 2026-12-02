"""Which build the dev server runs (X-Sentry-Mate-Build on every answer, as the real server) and the stand-in for a
server update (POST /__dev/new-build). Files under a build's address give the file of that path now."""

from __future__ import annotations

from .helpers import ServerCase


class Build(ServerCase):
    def test_every_answer_names_the_build_and_an_update_changes_it(self):
        c = self.c
        builds = set()
        for path in ("/", "/health", "/api/v1/me", "/core/router.js", "/cars/c1/health"):
            st, hd, _ = c.request("GET", path)
            self.assertEqual(st, 200, path)
            builds.add(hd.get("x-sentry-mate-build"))
        self.assertEqual(len(builds), 1, builds)
        before = builds.pop()
        self.assertTrue(before)

        self.assertEqual(c.request("GET", "/__dev/new-build")[0], 405)
        after = c.json("POST", "/__dev/new-build")["build"]
        self.assertNotEqual(after, before)
        for path in ("/health", "/api/v1/me", "/"):
            self.assertEqual(c.request("GET", path)[1].get("x-sentry-mate-build"), after, path)

    def test_the_page_names_the_build_it_is(self):
        """index.html names the build right after <head> (<meta name="sentry-mate-build">), as the real server: a
        page a cache kept from before an update can tell (ui/shared/build.js)."""
        c = self.c
        st, hd, page = c.request("GET", "/settings/integrations")
        self.assertEqual(st, 200)
        build = hd.get("x-sentry-mate-build")
        meta = f'<meta name="sentry-mate-build" content="{build}">'.encode()
        self.assertEqual(page.count(meta), 1, page[:400])
        self.assertLess(page.index(meta), page.index(b"<script"))
        after = c.json("POST", "/__dev/new-build")["build"]
        st, hd, page = c.request("GET", "/")
        self.assertEqual(hd.get("x-sentry-mate-build"), after)
        self.assertIn(f'<meta name="sentry-mate-build" content="{after}">'.encode(), page)
        self.assertNotIn(meta, page)
        # a file is never changed
        st, _, js = c.request("GET", "/core/app.js")
        self.assertNotIn(b"sentry-mate-build", js)

    def test_a_file_under_an_old_build_is_the_file_now(self):
        c = self.c
        st, hd, plain = c.request("GET", "/pages/health.js")
        self.assertEqual(st, 200)
        st, hd, old = c.request("GET", "/_v/0123456789abcdef/pages/health.js")
        self.assertEqual((st, old), (200, plain))
        self.assertEqual(hd.get("cache-control"), "no-cache")
        self.assertIn("javascript", hd.get("content-type"))
