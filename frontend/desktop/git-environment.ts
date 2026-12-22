/** Give background Git the existing SSH configuration without interactive prompts. */
export function gitSshEnvironment(): NodeJS.ProcessEnv {
  return {
    ...process.env,
    SSH_ASKPASS: 'false',
    SSH_ASKPASS_REQUIRE: 'force',
  }
}
