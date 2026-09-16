/** Read-only check of the real desktop catalog and provider availability. */
import { CompanyOsRpcClient, defaultRpcUrl } from "../rpc/client.ts";
import { parseConnectorTemplates, rpcMethods } from "../rpc/protocol.ts";
import { isAccountConnector, parseConnectorAccounts, parseSignInSetup } from "./model.ts";

const client = new CompanyOsRpcClient(defaultRpcUrl());
try {
  const catalog = await client.call(rpcMethods.readCompanyConnectors, {}, 30_000);
  const connectors = parseConnectorTemplates(catalog).filter((row) => isAccountConnector(row));
  const accounts = parseConnectorAccounts(catalog);
  const availability = [];
  for (const connector of connectors) {
    const setup = parseSignInSetup(await client.call(rpcMethods.readCompanyConnectorSignInSetup, { connectorKey: connector.key }, 65_000));
    availability.push({ connector: connector.key, status: setup.status });
  }
  console.log(JSON.stringify({ ok: true, accountCount: accounts.length, availability }));
} finally { client.close(); }
