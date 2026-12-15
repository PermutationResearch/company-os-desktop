"""Public authenticated WebSocket fixtures for the native catalog diagnostic."""

import asyncio
import json
from pathlib import Path
import socket
import sys
import tempfile
import unittest

from websockets.asyncio.server import serve

from catalog_readiness import check_catalogs


TOKEN = "1" * 64


class CatalogReadinessTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.token_file = Path(self.directory.name) / "rpc-token"
        self.token_file.write_text(TOKEN)
        self.token_file.chmod(0o600)
        self.frames = []
        self.authorized = []
        self.tasks = set()

    async def run_fixture(self, respond, *, cli=False):
        async def handler(socket):
            self.authorized.append(socket.request.headers.get("x-company-os-rpc-token") == TOKEN)
            active = {}

            async def dispatch(frame):
                try:
                    result = await respond(frame)
                    if result is not None:
                        await socket.send(json.dumps({"id": frame["id"], **result}))
                finally:
                    active.pop(frame["id"], None)

            try:
                async for raw in socket:
                    frame = json.loads(raw)
                    self.frames.append(frame)
                    if frame.get("cancel"):
                        task = active.get(frame["id"])
                        if task:
                            task.cancel()
                        continue
                    task = asyncio.create_task(dispatch(frame))
                    active[frame["id"]] = task
                    self.tasks.add(task)
            finally:
                for task in active.values():
                    task.cancel()
                await asyncio.gather(*self.tasks, return_exceptions=True)

        async with serve(handler, "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            if cli:
                child = await asyncio.create_subprocess_exec(
                    sys.executable, str(Path(__file__).with_name("catalog_readiness.py")),
                    "--url", f"ws://127.0.0.1:{port}", "--token-file", str(self.token_file),
                    "--required", "company-os", "--required", "codex", "--optional", "hermes",
                    "--readiness-timeout", "0.5", "--catalog-timeout", "0.1",
                    stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
                )
                try:
                    output, error = await asyncio.wait_for(child.communicate(), 2.0)
                    self.assertEqual(child.returncode, 0, error.decode())
                    result = json.loads(output)
                finally:
                    if child.returncode is None:
                        child.kill()
                    await child.wait()
            else:
                result = await check_catalogs(url=f"ws://127.0.0.1:{port}", token_file=self.token_file,
                                              required=["company-os", "codex"], optional=["hermes"],
                                              readiness_timeout=0.5, catalog_timeout=0.1)
        self.assertTrue(all(self.authorized), "Every IPC handshake must carry the token")
        self.assertTrue(all(task.done() for task in self.tasks), "Fixture owns and joins dispatch work")
        self.assertTrue(all(frame.get("method") in (None, "EngineReady", "ListHarnesses", "ListModels")
                            for frame in self.frames), "Probe must only issue read-only RPCs")
        return result

    @staticmethod
    async def healthy(frame):
        if frame["method"] == "EngineReady":
            return {"ok": {"ready": True}}
        if frame["method"] == "ListHarnesses":
            return {"ok": [{"id": name, "installed": True, "enabled": True}
                           for name in ("company-os", "codex", "hermes")]}
        return {"ok": [{"id": "fixture-model"}]}

    async def test_optional_adapter_refusal_preserves_required_catalog_results(self):
        async def respond(frame):
            if frame["method"] == "ListModels" and frame["params"]["harness"] == "hermes":
                return {"err": {"_tag": "Failed", "message": "hermes missing private-detail"}}
            return await self.healthy(frame)

        result = await self.run_fixture(respond)
        by_id = {row["harness"]: row for row in result["catalogs"]}
        self.assertTrue(result["required_catalogs_ready"])
        self.assertEqual(by_id["hermes"]["status"], "catalog_refused")
        self.assertEqual(by_id["codex"]["status"], "catalog_ready")
        self.assertNotIn("private-detail", json.dumps(result))

    async def test_documented_cli_reports_required_success_despite_optional_refusal(self):
        async def respond(frame):
            if frame["method"] == "ListModels" and frame["params"]["harness"] == "hermes":
                return {"err": {"_tag": "Failed", "message": "optional adapter absent"}}
            return await self.healthy(frame)

        result = await self.run_fixture(respond, cli=True)
        self.assertTrue(result["required_catalogs_ready"])
        self.assertEqual(result["catalogs"][-1]["status"], "catalog_refused")

    async def test_one_harness_timeout_is_bounded_without_hiding_other_results(self):
        async def respond(frame):
            if frame["method"] == "ListModels" and frame["params"]["harness"] == "codex":
                await asyncio.Future()
            return await self.healthy(frame)

        result = await asyncio.wait_for(self.run_fixture(respond), 1.0)
        by_id = {row["harness"]: row for row in result["catalogs"]}
        self.assertFalse(result["required_catalogs_ready"])
        self.assertEqual(by_id["codex"]["status"], "catalog_timeout")
        self.assertEqual(by_id["company-os"]["status"], "catalog_ready")
        self.assertEqual(by_id["hermes"]["status"], "catalog_ready")
        self.assertTrue(any(frame.get("cancel") for frame in self.frames), "Timed-out RPC must be cancelled")

    async def test_ipc_presence_waits_for_explicit_engine_readiness(self):
        readiness = 0

        async def respond(frame):
            nonlocal readiness
            if frame["method"] == "EngineReady":
                readiness += 1
                return {"ok": {"ready": readiness > 1}}
            return await self.healthy(frame)

        result = await self.run_fixture(respond)
        self.assertEqual(readiness, 2)
        self.assertEqual(result["ipc"], "ready")
        self.assertTrue(result["required_catalogs_ready"])

    async def test_initial_connection_refusal_is_retried_until_ipc_binds(self):
        reservation = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
        stop = asyncio.Event()

        async def handler(connection):
            self.authorized.append(connection.request.headers.get("x-company-os-rpc-token") == TOKEN)
            async for raw in connection:
                frame = json.loads(raw)
                self.frames.append(frame)
                reply = await self.healthy(frame)
                await connection.send(json.dumps({"id": frame["id"], **reply}))

        async def delayed_listener():
            await asyncio.sleep(0.05)
            async with serve(handler, sock=reservation):
                await stop.wait()

        listener = asyncio.create_task(delayed_listener())
        try:
            result = await asyncio.wait_for(check_catalogs(
                url=f"ws://127.0.0.1:{port}", token_file=self.token_file,
                required=["company-os"], readiness_timeout=0.5, catalog_timeout=0.1,
            ), 1.0)
            self.assertEqual(result["ipc"], "ready")
            self.assertTrue(result["required_catalogs_ready"])
            self.assertEqual(self.authorized, [True])
        finally:
            stop.set()
            await listener
            reservation.close()

    async def test_ipc_without_ready_signal_expires_without_probing_models(self):
        async def respond(frame):
            return {"ok": {"ready": False}}

        result = await asyncio.wait_for(self.run_fixture(respond), 1.5)
        self.assertEqual(result["ipc"], "readiness_timeout")
        self.assertFalse(result["required_catalogs_ready"])
        self.assertEqual(result["catalogs"], [])
        self.assertTrue(all(frame["method"] == "EngineReady" for frame in self.frames))

    async def test_missing_optional_installation_is_reported_without_a_model_call(self):
        async def respond(frame):
            if frame["method"] == "ListHarnesses":
                return {"ok": [{"id": name, "installed": name != "hermes", "enabled": True}
                               for name in ("company-os", "codex", "hermes")]}
            return await self.healthy(frame)

        result = await self.run_fixture(respond)
        self.assertTrue(result["required_catalogs_ready"])
        self.assertEqual(result["catalogs"][-1]["status"], "not_installed")
        self.assertFalse(any(frame.get("params", {}).get("harness") == "hermes" for frame in self.frames))

    async def test_empty_required_model_catalog_is_not_ready(self):
        async def respond(frame):
            if frame["method"] == "ListModels" and frame["params"]["harness"] == "codex":
                return {"ok": []}
            return await self.healthy(frame)

        result = await self.run_fixture(respond)
        self.assertFalse(result["required_catalogs_ready"])
        self.assertEqual(result["catalogs"][1]["status"], "invalid_model_catalog")

    async def test_unsafe_token_fails_before_any_ipc_handshake(self):
        self.token_file.chmod(0o644)
        result = await self.run_fixture(self.healthy)
        self.assertEqual(result["ipc"], "authority_unavailable")
        self.assertEqual(self.frames, [])
        self.assertEqual(self.authorized, [])

    async def test_nonfinite_deadlines_are_rejected_before_connecting(self):
        for options in [{"readiness_timeout": float("nan")}, {"catalog_timeout": float("inf")},
                        {"catalog_timeout": 0}]:
            with self.subTest(options=options), self.assertRaises(ValueError):
                await check_catalogs(url="ws://127.0.0.1:1", token_file=self.token_file,
                                     required=["company-os"], **options)


if __name__ == "__main__":
    unittest.main()
