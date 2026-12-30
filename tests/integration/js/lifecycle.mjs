// A @stellar/stellar-sdk script written as for any Soroban RPC, run against a Parhelion fork of
// mainnet: simulate, assemble, sign, send, poll getTransaction until SUCCESS, then read the
// balances back. Nothing in it is specific to Parhelion but the URL.
//
// PARHELION_URL: the node (default http://127.0.0.1:8000).
// PARHELION_RESULTS: if set, a file the results are appended to, for comparing runs.
import {
  Account,
  Address,
  BASE_FEE,
  Contract,
  Keypair,
  TransactionBuilder,
  nativeToScVal,
  rpc,
  scValToNative,
} from "@stellar/stellar-sdk";
import { record } from "./results.mjs";

const url = process.env.PARHELION_URL ?? "http://127.0.0.1:8000";
const server = new rpc.Server(url, { allowHttp: url.startsWith("http://") });

// The native XLM Stellar Asset Contract on mainnet.
const xlm = new Contract("CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA");
// Dev accounts 0 and 1 of `parhelion start`. Public keys, funded on the fork only.
const sender = Keypair.fromSecret("SATMJZDRBEXU64QLC5XLU56MF3E7UBTORAE5VGKN6HJIAEMIJIPUTZ2O");
const receiver = "GBNZ7RWUX7XLKQHCF2ZVTXS3MT6EYSATWUKQBDQDAVLYIH4A5V6UQK6R";
const amount = 50_000_000n; // 5 XLM

function check(ok, message) {
  if (!ok) {
    console.error(`FAIL ${message}`);
    process.exit(1);
  }
}

const { passphrase } = await server.getNetwork();

function build(source, operation) {
  return new TransactionBuilder(source, { fee: BASE_FEE, networkPassphrase: passphrase })
    .addOperation(operation)
    .setTimeout(300)
    .build();
}

async function balance(id) {
  // A read needs no signature and no existing source account.
  const read = build(new Account(sender.publicKey(), "0"), xlm.call("balance", new Address(id).toScVal()));
  const simulation = await server.simulateTransaction(read);
  check(rpc.Api.isSimulationSuccess(simulation), `balance of ${id}: ${simulation.error}`);
  return scValToNative(simulation.result.retval);
}

const senderBefore = await balance(sender.publicKey());
const receiverBefore = await balance(receiver);

const account = await server.getAccount(sender.publicKey());
const transfer = build(
  account,
  xlm.call(
    "transfer",
    new Address(sender.publicKey()).toScVal(),
    new Address(receiver).toScVal(),
    nativeToScVal(amount, { type: "i128" }),
  ),
);

const simulation = await server.simulateTransaction(transfer);
check(rpc.Api.isSimulationSuccess(simulation), `simulateTransaction: ${simulation.error}`);
record(`transfer minResourceFee ${simulation.minResourceFee}`);
record(`transfer transactionData ${simulation.transactionData.build().toXdr("base64")}`);
const prepared = rpc.assembleTransaction(transfer, simulation).build();
prepared.sign(sender);

const sent = await server.sendTransaction(prepared);
check(sent.status === "PENDING", `sendTransaction: ${sent.status} ${sent.errorResult?.toXdr("base64") ?? ""}`);

let result = await server.getTransaction(sent.hash);
for (let attempt = 0; result.status === rpc.Api.GetTransactionStatus.NOT_FOUND && attempt < 60; attempt++) {
  await new Promise((resolve) => setTimeout(resolve, 500));
  result = await server.getTransaction(sent.hash);
}
check(result.status === rpc.Api.GetTransactionStatus.SUCCESS, `getTransaction: ${result.status}`);
console.log(`ok   transaction ${sent.hash}: SUCCESS in ledger ${result.ledger}`);
record(`transfer ledger ${result.ledger}`);

check(
  result.returnValue?.type === "scvVoid",
  `transfer returned ${result.returnValue?.type}, not void`,
);
const sequence = (await server.getAccount(sender.publicKey())).sequenceNumber();
check(sequence === prepared.sequence, `sender sequence ${sequence}, expected ${prepared.sequence}`);
console.log(`ok   transfer returned void, sender sequence now ${sequence}`);
record(`transfer returnValue ${result.returnValue.toXdr("base64")}`);
record(`transfer sender sequence ${sequence}`);

const fee = BigInt(result.resultXdr.feeCharged);
const senderAfter = await balance(sender.publicKey());
const receiverAfter = await balance(receiver);
check(
  receiverAfter === receiverBefore + amount,
  `receiver: ${receiverBefore} + ${amount} should be ${receiverBefore + amount}, got ${receiverAfter}`,
);
check(
  senderAfter === senderBefore - amount - fee,
  `sender: ${senderBefore} - ${amount} - fee ${fee} should be ${senderBefore - amount - fee}, got ${senderAfter}`,
);
console.log(
  `ok   XLM transfer of ${amount} stroops: receiver ${receiverBefore} -> ${receiverAfter},` +
    ` sender ${senderBefore} -> ${senderAfter} (fee ${fee})`,
);
record(`transfer feeCharged ${fee}`);
record(`XLM receiver ${receiverBefore} -> ${receiverAfter}`);
record(`XLM sender ${senderBefore} -> ${senderAfter}`);
