const { Level } = require("@acme/logger");

export function handle(log: (path: string) => void): void {
  log(`/health ${Level.Info}`);
}
