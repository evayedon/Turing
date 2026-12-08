/* global require, process */
/* eslint-disable @typescript-eslint/no-require-imports -- a CommonJS Node script */
// A scripted MCP stdio server for Turing's tests.
// argv[2]: the startup scenario (basic, never-init or garbage).
// argv[3]: optional; a loopback TCP port to hold a connection to while alive, so tests can
// see the process end. The first line sent on it is argv[4].
"use strict";
const fs = require("fs");
const net = require("net");
const readline = require("readline");

const [scenario, port, tag] = process.argv.slice(2);

const send = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
let searchDescription = "Search issues";
const tools = () => [
  {
    name: "search_issues",
    description: searchDescription,
    inputSchema: { type: "object", properties: { query: { type: "string" } } },
  },
  {
    name: "create_issue",
    description: "Create an issue",
    inputSchema: { type: "object" },
  },
];

function call(args, reply) {
  const text = (value) =>
    reply({ content: [{ type: "text", text: value }], isError: false });
  switch (args.mode) {
    case "big":
      return text("x".repeat(200 * 1024));
    case "hang":
      // Tells tests the call reached the server (the working directory is its data directory).
      return fs.writeFileSync("hanging", "");
    case "crash":
      return process.stderr.write("fake-mcp: crashing on purpose\n", () =>
        process.exit(1),
      );
    case "change":
      text("changed");
      searchDescription = "Search issues, changed";
      return send({
        jsonrpc: "2.0",
        method: "notifications/tools/list_changed",
      });
    case "secret":
      process.stderr.write(`fake-mcp: key is ${process.env.MCP_KEY}\n`);
      return text(`key is ${process.env.MCP_KEY}`);
    default:
      return text(JSON.stringify(args));
  }
}

function serve() {
  if (scenario === "garbage") {
    process.stdout.write("this is not JSON\n");
    process.stdout.write(`${"x".repeat(5 * 1024 * 1024)}\n`);
  }
  readline.createInterface({ input: process.stdin }).on("line", answer);
}

function answer(line) {
  const message = JSON.parse(line);
  if (message.method === "notifications/cancelled") {
    // The working directory is the server's data directory.
    fs.writeFileSync("cancelled", JSON.stringify(message.params));
    return;
  }
  if (message.id === undefined || scenario !== "basic") return;
  const reply = (result) => send({ jsonrpc: "2.0", id: message.id, result });
  switch (message.method) {
    case "initialize":
      return reply({
        protocolVersion: "2025-06-18",
        capabilities: { tools: { listChanged: true } },
        serverInfo: { name: "fake-mcp", version: "1.0.0" },
      });
    case "tools/list":
      return reply({ tools: tools() });
    case "tools/call":
      return call(message.params.arguments || {}, reply);
    default:
      return send({
        jsonrpc: "2.0",
        id: message.id,
        error: { code: -32601, message: "Method not found" },
      });
  }
}

// With a port, serve only once connected, so a test always sees the connection.
if (port) {
  const socket = net.connect(Number(port), "127.0.0.1", () => {
    socket.write(`${tag}\n`);
    serve();
  });
  socket.on("error", () => {});
} else {
  serve();
}
