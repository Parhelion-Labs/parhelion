// Read functions of real mainnet protocols, simulated through @stellar/stellar-sdk on a Parhelion
// fork and on mainnet RPC. Each return value must be the same on both. The reads are ones that
// rarely change, so mainnet moving on between the two calls does not make them differ.
//
// PARHELION_URL: the node (default http://localhost:8000).
// MAINNET_RPC_URL: where the expected values come from (default https://mainnet.sorobanrpc.com).
// PARHELION_RESULTS: if set, a file the fork's results are appended to, for comparing runs.
import { Account, BASE_FEE, Contract, TransactionBuilder, rpc, scValToNative } from "@stellar/stellar-sdk";
import { record } from "./results.mjs";

const forkUrl = process.env.PARHELION_URL ?? "http://localhost:8000";
const mainnetUrl = process.env.MAINNET_RPC_URL ?? "https://mainnet.sorobanrpc.com";
const fork = new rpc.Server(forkUrl, { allowHttp: forkUrl.startsWith("http://") });
const mainnet = new rpc.Server(mainnetUrl, { allowHttp: mainnetUrl.startsWith("http://") });

// Blend v2.1 lending pool, the one in the v2.1 backstop's reward zone.
const blendPool = "CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO";
// Soroswap XLM/USDC pair, as the Soroswap factory's `get_pair` returns it.
const soroswapPair = "CAM7DY53G63XA4AJRS24Z6VFYAFSSF76C3RZ45BE5YU3FQS5255OOABP";
const reads = [
  ["Blend pool", blendPool, "get_config"],
  ["Blend pool", blendPool, "get_reserve_list"],
  ["Soroswap XLM/USDC pair", soroswapPair, "token_0"],
  ["Soroswap XLM/USDC pair", soroswapPair, "token_1"],
];

// The reads need no authorization, so the source account need not exist.
const source = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

// Each side's passphrase, as any client learns it.
const passphrases = new Map();
for (const server of [fork, mainnet]) passphrases.set(server, (await server.getNetwork()).passphrase);

async function simulate(server, contract, method) {
  const passphrase = passphrases.get(server);
  const tx = new TransactionBuilder(new Account(source, "0"), { fee: BASE_FEE, networkPassphrase: passphrase })
    .addOperation(new Contract(contract).call(method))
    .setTimeout(300)
    .build();
  const simulation = await server.simulateTransaction(tx);
  if (!rpc.Api.isSimulationSuccess(simulation)) {
    console.error(`FAIL ${method} on ${contract} at ${server.serverURL}: ${simulation.error}`);
    process.exit(1);
  }
  return simulation.result.retval;
}

const show = (value) =>
  JSON.stringify(scValToNative(value), (_, v) => (typeof v === "bigint" ? v.toString() : v));

let failed = false;
for (const [name, contract, method] of reads) {
  const expected = await simulate(mainnet, contract, method);
  const actual = await simulate(fork, contract, method);
  record(`${name} ${method}: ${actual.toXdr("base64")}`);
  if (actual.toXdr("base64") === expected.toXdr("base64")) {
    console.log(`ok   ${name} ${method}: ${show(actual)}, as on mainnet`);
  } else {
    console.error(`FAIL ${name} ${method}: fork ${show(actual)}, mainnet ${show(expected)}`);
    failed = true;
  }
}
process.exit(failed ? 1 : 0);
