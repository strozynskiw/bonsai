export interface AppConfig {
  retries: number;
  timeout: number;
  verbose: boolean;
}

const defaults: AppConfig = {
  retries: 3,
  timeout: 5000,
  verbose: false,
};

export function makeConfig(overrides: Partial<AppConfig> = {}): AppConfig {
  const config = defaults;
  Object.assign(config, overrides);
  return config;
}
