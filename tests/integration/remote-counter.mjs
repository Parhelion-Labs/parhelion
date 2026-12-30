// A pass-through JSON-RPC proxy that prints the method of every request it forwards, one line
// each, so a test can count the calls Parhelion makes to its provider.
//
//   node remote-counter.mjs <port> <upstream RPC URL>
//
// Anything but a POST gets 405 and is neither forwarded nor printed.
import { createServer } from "node:http";

const [port, upstream] = process.argv.slice(2);

createServer(async (request, response) => {
  if (request.method !== "POST") {
    response.writeHead(405).end();
    return;
  }
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  const body = Buffer.concat(chunks);
  let methods;
  try {
    methods = [JSON.parse(body)].flat().map((call) => call.method);
  } catch {
    methods = ["(unparsable)"];
  }
  console.log(methods.join(" "));
  try {
    const answer = await fetch(upstream, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body,
    });
    response.writeHead(answer.status, { "content-type": "application/json" });
    response.end(Buffer.from(await answer.arrayBuffer()));
  } catch (error) {
    response.writeHead(502).end(String(error));
  }
}).listen(Number(port), "127.0.0.1");
