#!/usr/bin/env python3
"""Bounded, authenticated IPC catalog diagnostics; never launches an engine.

Requires websockets>=14. Invoke with explicit required harnesses, for example:
  python3 scripts/catalog_readiness.py --required company-os --required codex \
      --optional hermes --readiness-timeout 30 --catalog-timeout 25
Catalog availability does not establish provider identity, quota, or reply success.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import json
import math
import os
from pathlib import Path
import re
import stat
from urllib.parse import urlparse


class RpcFailure(Exception):
    """A rejected or unavailable RPC; upstream text is intentionally not logged."""


def read_token(path: Path) -> str:
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
            raise PermissionError("IPC token must be a private file owned by the current user")
        raw = os.read(fd, 256).decode().strip()
        if not re.fullmatch(r"[0-9a-fA-F]{64}", raw):
            raise PermissionError("IPC token format is invalid")
        return raw
    finally:
        os.close(fd)


class Rpc:
    def __init__(self, socket):
        self.socket = socket
        self.pending = {}
        self.next_id = 0
        self.reader = asyncio.create_task(self._read())

    async def _read(self):
        try:
            async for message in self.socket:
                for line in message.splitlines():
                    frame = json.loads(line)
                    future = self.pending.get(frame.get("id"))
                    if future is None or future.done():
                        continue
                    if "err" in frame:
                        future.set_exception(RpcFailure("rpc_refused"))
                    elif "ok" in frame:
                        future.set_result(frame["ok"])
        except Exception:
            pass
        finally:
            for future in list(self.pending.values()):
                if not future.done():
                    future.set_exception(RpcFailure("ipc_disconnected"))

    async def call(self, method, params, timeout):
        self.next_id += 1
        request_id = self.next_id
        future = asyncio.get_running_loop().create_future()
        self.pending[request_id] = future
        try:
            async def exchange():
                await self.socket.send(json.dumps({"id": request_id, "method": method, "params": params}))
                return await future

            return await asyncio.wait_for(exchange(), timeout)
        except asyncio.TimeoutError:
            raise
        except Exception as error:
            raise RpcFailure("ipc_unavailable") from error
        finally:
            self.pending.pop(request_id, None)
            if not future.done() or future.cancelled():
                future.cancel()
                # Rust's public RPC cancellation frame stops only this request.
                with contextlib.suppress(Exception):
                    await asyncio.wait_for(self.socket.send(json.dumps({"id": request_id, "cancel": True})), 0.1)

    async def close(self):
        try:
            await self.socket.close()
        finally:
            self.reader.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await self.reader


async def connect_ready(url, token_file, timeout):
    from websockets.asyncio.client import connect

    deadline = asyncio.get_running_loop().time() + timeout
    while (remaining := deadline - asyncio.get_running_loop().time()) > 0:
        rpc = None
        ready = False
        try:
            token = read_token(token_file)
            socket = await connect(
                url, additional_headers={"x-company-os-rpc-token": token},
                open_timeout=min(remaining, 1.0), close_timeout=0.2, max_size=2 * 1024 * 1024,
            )
            rpc = Rpc(socket)
            remaining = deadline - asyncio.get_running_loop().time()
            reply = await rpc.call("EngineReady", {}, max(0.001, remaining))
            if isinstance(reply, dict) and reply.get("ready") is True:
                ready = True
                return rpc
        except PermissionError:
            raise
        except Exception:
            # Startup may not have bound IPC or written its rotating token yet.
            pass
        finally:
            if rpc is not None and not ready:
                await rpc.close()
        await asyncio.sleep(min(0.05, max(0, deadline - asyncio.get_running_loop().time())))
    raise asyncio.TimeoutError("ipc_readiness_timeout")


async def check_catalogs(*, url, token_file, required, optional=(), readiness_timeout=30.0, catalog_timeout=25.0):
    """Probe the public RPC surface and preserve every harness's outcome."""
    parsed = urlparse(url)
    if parsed.scheme != "ws" or parsed.hostname not in ("127.0.0.1", "localhost", "::1"):
        raise ValueError("IPC URL must be a local ws:// endpoint")
    if not required or not all(math.isfinite(value) and value > 0 for value in (readiness_timeout, catalog_timeout)):
        raise ValueError("Explicit required harnesses and positive deadlines are required")
    harnesses = list(dict.fromkeys([*required, *optional]))
    required = set(required)
    report = {"schema": "company_os.catalog_readiness.v1", "ipc": "unavailable", "catalogs": [],
              "required_catalogs_ready": False,
              "claim_boundary": "IPC/catalog responses only; provider identity, quota, successful reply and startup cause are unverified."}
    try:
        rpc = await connect_ready(url, token_file, readiness_timeout)
    except PermissionError:
        report["ipc"] = "authority_unavailable"
        return report
    except asyncio.TimeoutError:
        report["ipc"] = "readiness_timeout"
        return report
    try:
        report["ipc"] = "ready"
        try:
            descriptors = await rpc.call("ListHarnesses", {}, catalog_timeout)
            if not isinstance(descriptors, list) or any(not isinstance(row, dict) or not isinstance(row.get("id"), str) for row in descriptors):
                raise RpcFailure("invalid_harness_catalog")
            by_id = {row["id"]: row for row in descriptors}
            if len(by_id) != len(descriptors):
                raise RpcFailure("duplicate_harness_catalog")
        except (RpcFailure, asyncio.TimeoutError):
            report["catalogs"] = [{"harness": name, "required": name in required, "status": "harness_catalog_unavailable"} for name in harnesses]
            return report

        async def probe(name):
            row = {"harness": name, "required": name in required}
            descriptor = by_id.get(name)
            if descriptor is None or descriptor.get("installed") is False:
                return {**row, "status": "not_installed"}
            if descriptor.get("enabled") is False:
                return {**row, "status": "disabled"}
            try:
                models = await rpc.call("ListModels", {"harness": name, "force": False}, catalog_timeout)
                if not isinstance(models, list) or not models or any(not isinstance(model, dict) or not isinstance(model.get("id"), str) or not model["id"].strip() for model in models):
                    return {**row, "status": "invalid_model_catalog"}
                return {**row, "status": "catalog_ready", "model_count": len(models)}
            except asyncio.TimeoutError:
                return {**row, "status": "catalog_timeout"}
            except RpcFailure:
                return {**row, "status": "catalog_refused"}

        report["catalogs"] = await asyncio.gather(*(probe(name) for name in harnesses))
        report["required_catalogs_ready"] = all(row["status"] == "catalog_ready" for row in report["catalogs"] if row["required"])
        return report
    finally:
        await rpc.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="ws://127.0.0.1:27654")
    parser.add_argument("--token-file", type=Path, default=Path.home() / ".company-os-desktop/rpc-token")
    parser.add_argument("--required", action="append", required=True)
    parser.add_argument("--optional", action="append", default=[])
    parser.add_argument("--readiness-timeout", type=float, default=30.0)
    parser.add_argument("--catalog-timeout", type=float, default=25.0)
    args = parser.parse_args()
    result = asyncio.run(check_catalogs(url=args.url, token_file=args.token_file, required=args.required,
                                       optional=args.optional, readiness_timeout=args.readiness_timeout,
                                       catalog_timeout=args.catalog_timeout))
    print(json.dumps(result, indent=2))
    return 0 if result["required_catalogs_ready"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
