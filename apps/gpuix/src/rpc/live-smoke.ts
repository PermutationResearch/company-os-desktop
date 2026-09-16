import { CompanyOsRpcClient, defaultRpcUrl } from "./client.ts";
import { parseEngineInfo, rpcMethods } from "./protocol.ts";

const client = new CompanyOsRpcClient(defaultRpcUrl());

try {
  await client.call(rpcMethods.engineReady, {}, 15_000);
  const info = parseEngineInfo(await client.call(rpcMethods.engineInfo));
  console.log(
    JSON.stringify({
      ok: true,
      runtime: "company-os-desktop",
      workspaceScope: info.workspaceScope,
      deviceIdPresent: info.deviceId.length > 0,
    }),
  );
} finally {
  client.close();
}
