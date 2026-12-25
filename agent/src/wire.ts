// Keeps the connection to a provider open, so only the first request pays for DNS, TCP and TLS.
import http, { type IncomingMessage, type OutgoingHttpHeaders } from "node:http";
import https from "node:https";
import { isIP, type Socket } from "node:net";

/** An idle connection stays open this long: enough for an answer, some inputs and the next screenshot, and for a
 * task right after this one. */
const IDLE = 60_000;
const SOCKET = { keepAlive: true, noDelay: true, timeout: IDLE };

export class Wire {
  #url: URL;
  #agent: http.Agent;
  #dial: http.Agent["createConnection"];
  /** Opened ahead of time and not used yet. */
  #warm?: Socket;
  /** The one that was opened ahead of time and now carries requests. */
  #used?: Socket;
  /** When the last request went out. */
  #last = Date.now();
  #has_proxy = process.env.NODE_USE_ENV_PROXY === "1";

  constructor(url: string) {
    this.#url = new URL(url);
    const options = { ...SOCKET, proxyEnv: this.#has_proxy ? process.env : undefined };
    this.#agent = this.#is_secure ? new https.Agent(options) : new http.Agent(options);
    this.#dial = this.#agent.createConnection.bind(this.#agent);
    this.#agent.createConnection = (...args) => this.#take() ?? this.#dial(...args);
  }

  get #is_secure() {
    return this.#url.protocol === "https:";
  }

  /** Connects without sending a request. If that does not work, the first request tries again and reports it. */
  preconnect() {
    // The timers of idle connections stand still while the computer sleeps, the clock does not. The other side
    // has long forgotten such a connection, and a request on it would get no answer.
    if (Date.now() - this.#last > IDLE) this.close();
    if (this.#has_proxy || [this.#warm, ...Object.values(this.#agent.freeSockets).flat()].some(is_open)) return;
    const host = this.#url.hostname.replace(/^\[|\]$/g, "");
    const port = Number(this.#url.port) || (this.#is_secure ? 443 : 80);
    // An IP address must not be a server name.
    const tls = this.#is_secure ? { servername: isIP(host) ? "" : host, ALPNProtocols: ["http/1.1"] } : {};
    try {
      this.#warm = this.#dial({ ...SOCKET, host, port, ...tls }) as Socket;
      this.#warm.on("error", () => {}).unref();
    } catch {}
  }

  #take(): Socket | undefined {
    const socket = this.#warm;
    this.#warm = undefined;
    if (!is_open(socket)) return;
    this.#used = socket;
    return socket.ref();
  }

  /** `signal` also ends the answer that is still arriving. */
  post(body: string, headers: OutgoingHttpHeaders, signal: AbortSignal, again = true): Promise<IncomingMessage> {
    this.#last = Date.now();
    return new Promise((resolve, reject) => {
      const web = this.#is_secure ? https : http;
      const request = web.request(this.#url, { method: "POST", agent: this.#agent, headers, signal });
      let answered = false;
      request.on("response", (response) => (answered = true, resolve(response)));
      request.on("error", (error: NodeJS.ErrnoException) => {
        // The server may close an idle connection at the very moment the request goes out. That says nothing
        // about the server, so a new connection gets one try right away.
        const is_old = request.reusedSocket || request.socket && request.socket === this.#used;
        const is_stale = is_old && !answered && !signal.aborted && ["ECONNRESET", "EPIPE"].includes(error.code ?? "");
        if (is_stale && again) this.post(body, headers, signal, false).then(resolve, reject);
        else reject(error);
      });
      request.end(body);
    });
  }

  /** Closes everything that is open. A later request simply connects again. */
  close() {
    this.#warm?.destroy();
    this.#warm = undefined;
    this.#agent.destroy();
  }
}

const is_open = (socket?: Socket): socket is Socket => !!socket && !socket.destroyed && socket.writable;
