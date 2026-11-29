"""The second kind of export file, "plain_no_secrets" (a readable .tar with every secret left out), and its restore
on a fresh server: docs/ui-api.md, "Moving and first-run setup"."""

from __future__ import annotations

import base64
import hashlib
import tarfile
import io

from mockapi.resources.moving import PLAIN_ADD_AGAIN, EXPORT_SHA_MS

import unittest

from .helpers import Running
from .test_moving import DEV_KEY, PW, SEC, Uploads, _claimed


class OwnServer(unittest.TestCase):
    """A server of its own for each test: the tests change the set-up and the one export."""
    server_args = {}

    def setUp(self):
        self.server = Running(**self.server_args)
        self.c = self.server.client()
        if not self.server_args.get("needs_setup"):
            self.c.json("POST", "/api/v1/session", {"name": "admin", "password": PW})

    def tearDown(self):
        self.server.close()

    def advance(self, ms):
        self.server.app.clock.advance(ms)


class PlainExport(OwnServer):

    def test_kind_is_checked_and_sealed_is_the_default(self):
        c = self.c
        c.error("POST", "/api/v1/system/exports", 400, "bad_input", body={"password": PW, "kind": "zip"})
        e, _ = c.error("POST", "/api/v1/system/exports", 400, "bad_input", body={"password": PW, "kind": 3})
        self.assertIn("kind", e["fields"])
        e, _ = c.error("POST", "/api/v1/system/exports", 400, "bad_input", body={"password": PW, "kind": "zip"})
        self.assertIn("kind", e["fields"])
        e = c.json("POST", "/api/v1/system/exports", {"password": PW}, expect=201)
        self.assertEqual((e["kind"], e["left_out"], e["add_again"]), ("sealed", None, None))
        self.assertEqual(e["progress"]["steps"], 3)
        self.advance(3 * SEC)
        e = c.get(f"/api/v1/system/exports/{e['id']}")
        self.assertEqual((e["state"], e["kind"], e["left_out"], e["add_again"]), ("ready", "sealed", None, None))
        self.assertTrue(e["file_name"].endswith(".smexport"))
        c.json("DELETE", f"/api/v1/system/exports/{e['id']}")
        e = c.json("POST", "/api/v1/system/exports", {"password": PW, "kind": "sealed"}, expect=201)
        self.assertEqual(e["kind"], "sealed")

    def test_wrong_password_still_asked_for_a_plain_file(self):
        self.c.error("POST", "/api/v1/system/exports", 403, "wrong_password",
                     body={"password": "nope", "kind": "plain_no_secrets"})

    def test_four_steps_a_decrypting_phase_and_a_readable_tar(self):
        c = self.c
        e = c.json("POST", "/api/v1/system/exports", {"password": PW, "kind": "plain_no_secrets"}, expect=201)
        self.assertEqual(e["kind"], "plain_no_secrets")
        self.assertRegex(e["file_name"], r"^sentry-mate-\d{4}-\d\d-\d\d-plain\.tar$")
        self.assertEqual((e["phase"], e["progress"]["step"], e["progress"]["steps"]), ("counting", 1, 4))
        self.assertIsNone(e["left_out"])
        self.advance(600)
        self.assertEqual(c.get(f"/api/v1/system/exports/{e['id']}")["phase"], "waiting")
        self.advance(1_200)
        e = c.get(f"/api/v1/system/exports/{e['id']}")
        self.assertEqual((e["phase"], e["progress"]["step"]), ("collecting", 3))
        self.advance(1_500)  # the sealed kind is ready here: a plain one reads every file once more
        e = c.get(f"/api/v1/system/exports/{e['id']}")
        p = e["progress"]
        self.assertEqual((e["state"], e["phase"], p["phase"], p["step"], p["steps"]), ("preparing", "decrypting", "decrypting", 4, 4))
        self.assertTrue(0 <= p["percent"] < 100, p)
        self.assertIsNone(e["left_out"])
        self.advance(1_000)
        e = c.get(f"/api/v1/system/exports/{e['id']}")
        self.assertEqual((e["state"], e["checksum"]["state"]), ("ready", "working"))
        self.assertIsNone(e["progress"])
        names = [x["what"] for x in e["left_out"]]
        self.assertIn("the MQTT password", names)
        self.assertIn("the CAN Bridge upload tokens", names)
        for x in e["left_out"]:
            self.assertEqual(set(x), {"what", "files", "why"})
        self.assertEqual(e["add_again"], PLAIN_ADD_AGAIN)
        self.advance(EXPORT_SHA_MS)
        e = c.get(f"/api/v1/system/exports/{e['id']}")
        st, hd, whole = c.request("GET", e["url"])
        self.assertEqual(st, 200)
        self.assertEqual(len(whole), e["size"])
        self.assertEqual(e["sha256"], hashlib.sha256(whole).hexdigest())
        self.assertIn("-plain.tar", hd["content-disposition"])
        self.assertEqual(whole[:11], b"README.txt\0")
        self.assertEqual(whole[257:263], b"ustar\0")
        with tarfile.open(fileobj=io.BytesIO(whole)) as tf:
            self.assertEqual(tf.getnames()[0], "README.txt")
        for secret in (b"SMRK", b"password", b"token"):
            self.assertNotIn(secret, whole.lower() if secret != b"SMRK" else whole)

    def test_one_at_a_time_across_kinds(self):
        c = self.c
        c.json("POST", "/api/v1/system/exports", {"password": PW, "kind": "plain_no_secrets"}, expect=201)
        c.error("POST", "/api/v1/system/exports", 409, "export_preparing", body={"password": PW})


class PlainRestore(Uploads, OwnServer):
    server_args = {"needs_setup": True}

    def plain_bytes(self):
        from mockapi.resources.moving import plain_tar
        return plain_tar("ex-test")

    def start_plain(self, c, data, expect=201, **body):
        b = {"name": "sentry-mate-2026-11-17-plain.tar", "size": len(data),
             "header": base64.b64encode(data[:65536]).decode()}
        b.update(body)
        return c.json("POST", "/api/v1/setup/restore", b, expect=expect)

    def test_a_plain_file_needs_an_admin_and_no_recovery_key(self):
        c = _claimed(self.server)
        data = self.plain_bytes()
        head = base64.b64encode(data[:65536]).decode()
        base = {"name": "x-plain.tar", "size": len(data), "header": head}
        e, _ = c.error("POST", "/api/v1/setup/restore", 422, "invalid", body=dict(base))
        self.assertEqual(set(e["fields"]), {"admin_name", "admin_password"})
        e, _ = c.error("POST", "/api/v1/setup/restore", 422, "invalid",
                       body=dict(base, admin_name="  ", admin_password="a long password"))
        self.assertEqual(set(e["fields"]), {"admin_name"})
        e, _ = c.error("POST", "/api/v1/setup/restore", 422, "invalid",
                       body=dict(base, admin_name="owner", admin_password=""))
        self.assertEqual(set(e["fields"]), {"admin_password"})
        e, _ = c.error("POST", "/api/v1/setup/restore", 422, "invalid",
                       body=dict(base, admin_name="x" * 65, admin_password="a long password"))
        self.assertEqual(set(e["fields"]), {"admin_name"})
        e, _ = c.error("POST", "/api/v1/setup/restore", 400, "bad_input",
                       body=dict(base, admin_name="owner", admin_password="a long password", recovery_key=DEV_KEY))
        self.assertIn("recovery_key", e["fields"])
        # a sealed file takes no admin
        sealed = self.export_bytes()
        e, _ = c.error("POST", "/api/v1/setup/restore", 400, "bad_input",
                       body={"name": "x.smexport", "size": len(sealed), "recovery_key": DEV_KEY,
                             "header": base64.b64encode(sealed[:65536]).decode(), "admin_name": "owner"})
        self.assertIn("admin_name", e["fields"])
        # a tar that does not begin with README.txt is no export (the sealed path asks for its key)
        other = bytearray(data)
        other[0:10] = b"other.json"
        c.error("POST", "/api/v1/setup/restore", 400, "bad_input",
                body={"name": "x.tar", "size": len(other), "header": base64.b64encode(bytes(other)).decode()})
        # nothing was started by the refusals
        c.error("GET", "/api/v1/setup/job", 404, "no_such_job")

    def test_restore_makes_the_admin_and_answers_with_the_new_key(self):
        c = _claimed(self.server)
        data = self.plain_bytes()
        j = self.start_plain(c, data, admin_name=" owner ", admin_password="a long password")
        self.assertEqual((j["kind"], j["state"], j["export_kind"]), ("restore", "uploading", "plain_no_secrets"))
        st, _, raw = self.send(c, data, 0, len(data))
        self.assertEqual(st, 200, raw)
        self.assertEqual(c.get("/api/v1/setup/job")["state"], "checking")
        self.advance(3000)
        self.advance(2000)
        j = c.get("/api/v1/setup/job")
        self.assertEqual((j["state"], j["export_kind"]), ("done", "plain_no_secrets"))
        r = j["result"]
        self.assertEqual((r["kind"], r["admin"], r["add_again"]), ("plain_no_secrets", "owner", PLAIN_ADD_AGAIN))
        self.assertRegex(r["recovery_key"], r"^SMRK(-[0-9A-Z]{4}){13}$")
        self.assertNotEqual(r["recovery_key"], DEV_KEY)
        # the same key on every look: it is shown once on the page, the server keeps it until it is saved
        self.assertEqual(c.get("/api/v1/setup/job")["result"]["recovery_key"], r["recovery_key"])
        # who can sign in: the new admin; the others need a password
        s = self.server.client()
        self.assertEqual(s.json("POST", "/api/v1/session", {"name": "owner", "password": "a long password"})["status"],
                         "done")
        rows = {a["name"]: a for a in s.get("/api/v1/accounts")["items"]}
        self.assertEqual(sorted(rows), ["alex", "owner", "watch"])
        self.assertEqual({n: a["password_needed"] for n, a in rows.items()},
                         {"owner": False, "watch": True, "alex": True})
        self.assertEqual(rows["owner"]["role"], "admin")
        w = self.server.client()
        w.request("POST", "/api/v1/session", {"name": "watch", "password": PW})
        w.error("GET", "/api/v1/me", 401, "not_signed_in")
        # an admin sets the password: it is no longer needed
        a = rows["watch"]
        s.json("PATCH", f"/api/v1/accounts/{a['id']}", {"version": a["version"], "password": "a new password",
                                                           "confirm_password": "a long password"})
        self.assertFalse(s.get(f"/api/v1/accounts/{a['id']}")["password_needed"])
        # the notice for admins, and the recovery key waits to be saved
        n = {x["code"]: x for x in s.get("/api/v1/notices")["items"]}
        note = n["plain_restore_add_again"]
        self.assertEqual((note["level"], note["fix_link"]), ("warning", "/settings/integrations"))
        self.assertEqual(note["detail"]["items"], PLAIN_ADD_AGAIN)
        self.assertEqual(note["detail"]["at_ms"], note["since_ms"])
        self.assertIn("recovery_key_unsaved", n)
        # gone after 30 days
        self.advance(31 * 86_400_000)
        s2 = self.server.client()
        s2.json("POST", "/api/v1/session", {"name": "owner", "password": "a long password"})
        self.assertNotIn("plain_restore_add_again", [x["code"] for x in s2.get("/api/v1/notices")["items"]])

    def test_a_sealed_restore_says_so_and_has_no_plain_fields(self):
        c = _claimed(self.server)
        data = self.export_bytes()
        j = self.start(c, data)
        self.assertEqual(j["export_kind"], "sealed")
        off, n = 0, j["chunk_max_bytes"]
        while off < len(data):
            self.send(c, data, off, n)
            off += n
        self.advance(5000)
        r = c.get("/api/v1/setup/job")["result"]
        self.assertEqual((r["kind"], r["admin"], r["add_again"], r["recovery_key"]), ("sealed", None, None, None))

    def test_the_file_the_dev_server_made_restores_on_a_fresh_one(self):
        src = Running()
        try:
            c = src.client()
            c.json("POST", "/api/v1/session", {"name": "admin", "password": PW})
            e = c.json("POST", "/api/v1/system/exports", {"password": PW, "kind": "plain_no_secrets"}, expect=201)
            src.app.clock.advance(10 * SEC)
            e = c.get(f"/api/v1/system/exports/{e['id']}")
            _, _, whole = c.request("GET", e["url"])
        finally:
            src.close()
        c = _claimed(self.server)
        j = self.start_plain(c, whole, name=e["file_name"], admin_name="owner", admin_password="a long password")
        self.assertEqual(j["export_kind"], "plain_no_secrets")
