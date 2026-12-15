"""Read-only check for an installed owner/admin workspace with a ready model.

Run with uv run --with 'websockets>=14,<17' scripts/smoke_workspace_readiness.py
The desktop must already be open. Does not send a prompt or make decisions.
"""

import asyncio
from datetime import datetime, timezone
from pathlib import Path

from catalog_readiness import RpcFailure, connect_ready


async def check():
    rpc = await connect_ready(
        "ws://127.0.0.1:27654", Path.home() / ".company-os-desktop/rpc-token", 10
    )
    failed = []
    try:
        company = (await rpc.call("ReadCompanyIdentity", {}, 10)).get("companyId")
        if not company:
            raise RuntimeError("No active company")
        for label, method, params in (
            ("Owner inbox", "ReadCompanyInbox", {}),
            ("Model check", "ReadCompanyFirstRun", {}),
            ("Home refresh", "ReadCompanyFirstRun", {"deferModelCheck": True}),
        ):
            try:
                result = await rpc.call(method, params, 100 if label == "Model check" else 10)
                if result.get("companyId") != company:
                    raise RuntimeError("Workspace changed during the check")
                if method == "ReadCompanyInbox":
                    if not isinstance(result.get("approvals"), list):
                        raise RuntimeError("Missing approval list")
                    now = datetime.now(timezone.utc)
                    for item in result["approvals"]:
                        expires = item.get("expiresAt")
                        if expires and datetime.fromisoformat(expires.replace("Z", "+00:00")) <= now:
                            raise RuntimeError("Expired approval in active Inbox")
                elif not (result.get("principalActive") and result.get("modelReady")):
                    raise RuntimeError("No verified route")
            except (RpcFailure, RuntimeError, asyncio.TimeoutError) as error:
                print(f"{label} failed ({error or 'timeout'})")
                failed.append(label)
            else:
                print(f"{label} passed")
    finally:
        await rpc.close()
    return bool(failed)


if __name__ == "__main__":
    raise SystemExit(asyncio.run(check()))
