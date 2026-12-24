"use strict";

const net = require("node:net");

const PANEL_PORT = 10000;
const HANDED_OVER_FD = 3;

if (process.env.LISTEN_PID === String(process.pid) && Number(process.env.LISTEN_FDS) >= 1) {
  const listen = net.Server.prototype.listen;
  net.Server.prototype.listen = function (...args) {
    const first = args[0];
    const port = typeof first === "object" && first !== null ? first.port : first;
    if (Number(port) !== PANEL_PORT) return listen.apply(this, args);
    net.Server.prototype.listen = listen;
    const onListening = args.filter((arg) => typeof arg === "function").slice(-1);
    return listen.call(this, { fd: HANDED_OVER_FD }, ...onListening);
  };
}

delete process.env.LISTEN_PID;
delete process.env.LISTEN_FDS;
delete process.env.LISTEN_FDNAMES;
