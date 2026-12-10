import { makeConfig, type AppConfig } from './config.ts';

export interface Server {
  config: AppConfig;
  start(): string;
}

export function createServer(overrides: Partial<AppConfig> = {}): Server {
  const config = makeConfig(overrides);
  return {
    config,
    start() {
      return `listening with ${config.retries} retries, ${config.timeout}ms timeout`;
    },
  };
}
