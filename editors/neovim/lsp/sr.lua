-- The native Rust server of Subrosa. `plugin/subrosa.lua` enables it. With no root, one server serves each Rust buffer,
-- and `sr` finds the project of each file.
return {
  cmd = { 'sr', 'lsp' },
  filetypes = { 'rust' },
  capabilities = {
    -- The plugin sends each save of a project file, so each host gets the same events.
    workspace = { didChangeWatchedFiles = { dynamicRegistration = false } },
    experimental = { commands = { commands = { 'subrosa.run' } } },
  },
}
