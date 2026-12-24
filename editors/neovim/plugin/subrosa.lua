-- Neovim client of the Subrosa editor preview, `sr lsp`. Add `editors/neovim` to 'runtimepath' once. Neovim 0.11 then starts the
-- server for each Rust buffer. Set `vim.g.subrosa_rust_provider` to another name to keep that provider.
if vim.fn.has('nvim-0.11') == 0 or (vim.g.subrosa_rust_provider or 'sr') ~= 'sr' then
  return
end
vim.lsp.enable('sr')
-- Runs the tests or the program of a code lens in a terminal. `vim.lsp.codelens.run()` starts the lens of the line.
vim.lsp.commands['subrosa.run'] = function(command)
  local run = command.arguments[1]
  vim.cmd('botright new')
  vim.fn.jobstart(vim.list_extend({ 'sr' }, run.args), { cwd = run.cwd, term = true })
end
local group = vim.api.nvim_create_augroup('subrosa_rust', {})
-- The first Rust buffer tells the setup step when Neovim cannot find `sr`.
vim.api.nvim_create_autocmd('FileType', {
  group = group,
  pattern = 'rust',
  once = true,
  callback = function()
    if vim.fn.executable('sr') == 0 then
      vim.notify('SR8301: Put sr on the Neovim PATH, then reopen the Rust file.', vim.log.levels.WARN)
    end
  end,
})
-- A save of a project file starts the saved check, as the Vim client does.
vim.api.nvim_create_autocmd('BufWritePost', {
  group = group,
  pattern = { 'subrosa.toml', 'subrosa.lock', 'subrosa.rules', 'Cargo.toml', 'Cargo.lock' },
  callback = function(args)
    local change = { changes = { { uri = vim.uri_from_bufnr(args.buf), type = 2 } } }
    for _, client in ipairs(vim.lsp.get_clients({ name = 'sr' })) do
      client:notify('workspace/didChangeWatchedFiles', change)
    end
  end,
})
-- Another Rust server on the same buffer keeps the buffer. Subrosa leaves it and reports the conflict.
vim.api.nvim_create_autocmd('LspAttach', {
  group = group,
  callback = function(args)
    local sr = vim.lsp.get_clients({ bufnr = args.buf, name = 'sr' })[1]
    local other = vim.lsp.get_clients({ bufnr = args.buf, name = 'rust_analyzer' })[1]
    if sr and other then
      vim.lsp.buf_detach_client(args.buf, sr.id)
      vim.notify('SR8301: Rust provider rust_analyzer is active. Subrosa leaves it active.', vim.log.levels.WARN)
    end
  end,
})
