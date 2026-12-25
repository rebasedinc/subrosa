// VS Code client of the Subrosa editor preview, `sr lsp`. It uses the extension API and no npm package. To try a change,
// link this directory as `~/.vscode/extensions/rebasedinc.subrosa-rust-0.1.0`, then reload VS Code.
// The first Rust file starts the server. The client declares no pull diagnostics, so the server pushes each list.
'use strict';
const vscode = require('vscode');
const { spawn } = require('child_process');

const RUST = { language: 'rust', scheme: 'file' };
// The project files that start the saved check when they change. The Vim client sends the same files.
const WATCHED = '**/{subrosa.toml,subrosa.lock,subrosa.rules,Cargo.toml,Cargo.lock}';
// The errors of a canceled request and of changed content. A newer answer follows, so the client shows neither.
const QUIET = [-32800, -32801];
// Where a developer gets `sr`.
const INSTALL = 'https://github.com/rebasedinc/subrosa/releases';

let context;
let hinted;
let lensed;
let server = null;
let output;
let lists;
let progress;
let warned = false;
let registered = false;

function warn(message) {
  output.appendLine(message);
  vscode.window.showWarningMessage(message);
}

const position = (p) => new vscode.Position(p.line, p.character);
const range = (r) => new vscode.Range(position(r.start), position(r.end));
const location = (l) => new vscode.Location(vscode.Uri.parse(l.uri), range(l.range));
const edit = (e) => new vscode.TextEdit(range(e.range), e.newText);
const point = (p) => ({ line: p.line, character: p.character });
const span = (r) => ({ start: point(r.start), end: point(r.end) });
const document = (d) => ({ textDocument: { uri: d.uri.toString() } });
const at = (d, p) => ({ ...document(d), position: point(p) });

function diagnostic(d) {
  // LSP counts severities from 1, and VS Code from 0.
  const item = new vscode.Diagnostic(range(d.range), d.message, (d.severity ?? 1) - 1);
  item.source = d.source;
  item.code = d.code;
  return item;
}

const serverPath = () => vscode.workspace.getConfiguration('subrosa.rust').get('server.path') || 'sr';

// The connection to `sr lsp`. It starts with the first Rust document, and it is null for another provider.
function connect() {
  if (server) return server;
  const provider = vscode.workspace.getConfiguration('subrosa.rust').get('provider');
  const other = provider !== 'sr' ? provider : vscode.extensions.getExtension('rust-lang.rust-analyzer') && 'rust-analyzer';
  if (other) {
    if (!warned) warn(`SR8301: Rust provider ${other} is active. Subrosa leaves it active and starts no server.`);
    warned = true;
    return null;
  }
  const program = serverPath();
  const child = spawn(program, ['lsp'], { stdio: 'pipe' });
  const pending = new Map();
  // The messages that wait for the reply of `initialize`.
  const held = [];
  let next = 0;
  let input = Buffer.alloc(0);
  let failed = false;
  const write = (message) => {
    const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...message }));
    child.stdin.write(Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`), body]));
  };
  const conn = {
    child,
    open: new Set(),
    ready: false,
    send: (message) => (conn.ready ? write(message) : held.push(message)),
    notify: (method, params) => conn.send({ method, params }),
    request: (method, params, token) =>
      new Promise((resolve, reject) => {
        const id = ++next;
        pending.set(id, { resolve, reject });
        (method === 'initialize' ? write : conn.send)({ id, method, params });
        token?.onCancellationRequested(() => conn.notify('$/cancelRequest', { id }));
      }),
  };
  child.stdout.on('data', (chunk) => {
    input = Buffer.concat([input, chunk]);
    for (;;) {
      const head = input.indexOf('\r\n\r\n');
      const length = Number(/Content-Length: (\d+)/i.exec(input.subarray(0, Math.max(head, 0)).toString())?.[1]);
      if (head < 0 || !(input.length >= head + 4 + length)) return;
      const message = JSON.parse(input.subarray(head + 4, head + 4 + length).toString());
      input = input.subarray(head + 4 + length);
      if (!message.method) {
        const call = pending.get(message.id);
        pending.delete(message.id);
        if (message.error) call?.reject(message.error);
        else call?.resolve(message.result);
      } else if (message.id !== undefined) {
        // The server asks for a progress token, or for new inlay hints and code lenses. It reads no reply.
        if (message.method === 'workspace/inlayHint/refresh') hinted.fire();
        if (message.method === 'workspace/codeLens/refresh') lensed.fire();
        write({ id: message.id, result: null });
      } else {
        notified(message);
      }
    }
  });
  // An `sr` from before the preview has no `lsp` command, and says so with SR0001.
  let old = false;
  child.stderr.on('data', (chunk) => {
    old ||= /SR0001/.test(chunk.toString());
    output.append(chunk.toString());
  });
  // A broken pipe follows the end of the server, which `close` reports.
  child.stdin.on('error', (error) => output.appendLine(`sr lsp: ${error.message}`));
  child.on('error', (error) => {
    failed = true;
    warn(error.code === 'ENOENT'
      ? `SR8301: Subrosa Rust cannot find ${program}. Install sr (${INSTALL}), or set subrosa.rust.server.path, then reopen the Rust file.`
      : `SR8301: Cannot start ${program} lsp: ${error.message}`);
  });
  child.on('close', (code) => {
    // The reason of the stop is reported below, so each pending call ends quietly.
    for (const call of pending.values()) call.reject({ code: -32800, message: 'The server stopped.' });
    if (server !== conn) return;
    server = null;
    lists.clear();
    progress.hide();
    if (code && old) warn(`SR8301: This sr has no editor. Run \`sr self update\` (${INSTALL}), then reopen the Rust file.`);
    else if (code && !failed) warn(`SR8301: sr lsp stopped with exit code ${code}. See the Subrosa Rust output, then reopen the Rust file.`);
  });
  server = conn;
  const signatureInformation = { parameterInformation: { labelOffsetSupport: true } };
  const capabilities = {
    window: { workDoneProgress: true },
    textDocument: { rename: { prepareSupport: true }, signatureHelp: { signatureInformation } },
    workspace: {
      codeLens: { refreshSupport: true },
      inlayHint: { refreshSupport: true },
      workspaceEdit: { documentChanges: true, resourceOperations: ['rename'] },
    },
    experimental: { commands: { commands: ['subrosa.run'] } },
  };
  conn.request('initialize', { processId: process.pid, rootUri: null, capabilities }).then((reply) => {
    conn.ready = true;
    write({ method: 'initialized', params: {} });
    held.splice(0).forEach(write);
    register(reply.capabilities);
  }, (error) => QUIET.includes(error.code) || warn(`SR8301: ${error.message}`));
  vscode.workspace.textDocuments.forEach(opened);
  return conn;
}

function notified({ method, params }) {
  if (method === 'textDocument/publishDiagnostics') {
    // A list for an older version of an open document is stale. The server sends the list of the new version.
    const open = vscode.workspace.textDocuments.find((d) => d.uri.toString() === params.uri);
    if (params.version === undefined || open?.version === params.version) {
      lists.set(vscode.Uri.parse(params.uri), params.diagnostics.map(diagnostic));
    }
  } else if (method === '$/progress') {
    if (params.value.kind === 'begin') progress.show();
    else progress.hide();
  } else if (method === 'window/logMessage') {
    output.appendLine(params.message);
    vscode.window.setStatusBarMessage(params.message, 10000);
  }
}

// The converted answer of a request. The output shows each reason of the server, and the status bar shows it unless the
// request is `quiet`: one that the user did not start.
async function ask(method, params, token, convert, quiet) {
  if (!server) return undefined;
  try {
    const result = await server.request(method, params, token);
    return result === null ? undefined : convert(result);
  } catch (error) {
    if (!QUIET.includes(error.code)) {
      output.appendLine(`${method}: ${error.message}`);
      if (!quiet) vscode.window.setStatusBarMessage(error.message, 10000);
    }
    return undefined;
  }
}

// The converted answer of a rename. VS Code shows the message of an `Error` at the name.
async function rename(method, params, token, convert) {
  const result = await server?.request(method, params, token).catch((error) => {
    throw new Error(error.message);
  });
  return result && convert(result);
}

// The edit of a rename: the changes of each document, then the files that move. The server read each open document at its
// version, and each other file from the disk. A newer text refuses the edit.
function changes({ documentChanges }) {
  const all = new vscode.WorkspaceEdit();
  for (const { textDocument, edits, oldUri, newUri } of documentChanges) {
    if (oldUri) {
      all.renameFile(vscode.Uri.parse(oldUri), vscode.Uri.parse(newUri));
      continue;
    }
    const uri = vscode.Uri.parse(textDocument.uri);
    const shown = vscode.workspace.textDocuments.find((d) => d.uri.toString() === uri.toString());
    const { version } = textDocument;
    if (version === null ? shown?.isDirty : version !== shown?.version) throw new Error('A file changed during the rename.');
    all.set(uri, edits.map(edit));
  }
  return all;
}

// Runs `sr` for a code lens in a terminal. VS Code first saves the open files, unless the user set `task.saveBeforeRun`.
function run({ cwd, args }) {
  const scope = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(cwd)) ?? vscode.TaskScope.Workspace;
  const task = new vscode.Task({ type: 'subrosa', args }, scope, args.join(' '), 'sr', new vscode.ProcessExecution(serverPath(), args, { cwd }));
  task.presentationOptions = { clear: true };
  return vscode.tasks.executeTask(task);
}

// Registers each operation that the server gives, one time.
function register(caps) {
  if (registered) return;
  registered = true;
  const l = vscode.languages;
  const selection = (s) => new vscode.SelectionRange(range(s.range), s.parent && selection(s.parent));
  const item = (i) => new vscode.CallHierarchyItem(
    i.kind - 1, i.name, i.detail ?? '', vscode.Uri.parse(i.uri), range(i.range), range(i.selectionRange));
  // The server finds an item again by its name and the place of that name.
  const named = (i) => ({ item: { name: i.name, uri: i.uri.toString(), selectionRange: span(i.selectionRange) } });
  // The numbers of the kinds are those of LSP.
  const hint = (h) => Object.assign(new vscode.InlayHint(position(h.position), h.label, h.kind),
    { paddingLeft: h.paddingLeft, paddingRight: h.paddingRight, tooltip: h.tooltip });
  const completion = ({ label, labelDetails, kind, detail, sortText, additionalTextEdits = [] }) =>
    Object.assign(new vscode.CompletionItem({ label, ...labelDetails }, kind - 1), {
      detail, sortText, additionalTextEdits: additionalTextEdits.map((e) => vscode.TextEdit.replace(range(e.range), e.newText)),
    });
  const signature = (s) => {
    const shown = new vscode.SignatureInformation(s.label, s.documentation && new vscode.MarkdownString(s.documentation.value));
    shown.parameters = s.parameters.map((p) => new vscode.ParameterInformation(p.label));
    return shown;
  };
  const format = (method, params, o, t) => ask(`textDocument/${method}`,
    { ...params, options: { tabSize: o.tabSize, insertSpaces: o.insertSpaces } }, t, (r) => r.map(edit));
  const providers = [
    caps.definitionProvider && l.registerDefinitionProvider(RUST, {
      provideDefinition: (d, p, t) => ask('textDocument/definition', at(d, p), t, (r) => r.map(location)),
    }),
    caps.referencesProvider && l.registerReferenceProvider(RUST, {
      provideReferences: (d, p, c, t) =>
        ask('textDocument/references', { ...at(d, p), context: c }, t, (r) => r.map(location)),
    }),
    caps.typeDefinitionProvider && l.registerTypeDefinitionProvider(RUST, {
      provideTypeDefinition: (d, p, t) => ask('textDocument/typeDefinition', at(d, p), t, (r) => r.map(location)),
    }),
    caps.implementationProvider && l.registerImplementationProvider(RUST, {
      provideImplementation: (d, p, t) => ask('textDocument/implementation', at(d, p), t, (r) => r.map(location)),
    }),
    caps.documentHighlightProvider && l.registerDocumentHighlightProvider(RUST, {
      // LSP counts kinds from 1, and VS Code from 0. A highlight with no kind marks a name.
      provideDocumentHighlights: (d, p, t) => ask('textDocument/documentHighlight', at(d, p), t,
        (r) => r.map((h) => new vscode.DocumentHighlight(range(h.range), (h.kind ?? 1) - 1))),
    }),
    caps.callHierarchyProvider && l.registerCallHierarchyProvider(RUST, {
      prepareCallHierarchy: (d, p, t) => ask('textDocument/prepareCallHierarchy', at(d, p), t, (r) => r.map(item)),
      provideCallHierarchyIncomingCalls: (i, t) => ask('callHierarchy/incomingCalls', named(i), t,
        (r) => r.map((c) => new vscode.CallHierarchyIncomingCall(item(c.from), c.fromRanges.map(range)))),
      provideCallHierarchyOutgoingCalls: (i, t) => ask('callHierarchy/outgoingCalls', named(i), t,
        (r) => r.map((c) => new vscode.CallHierarchyOutgoingCall(item(c.to), c.fromRanges.map(range)))),
    }),
    caps.completionProvider && l.registerCompletionItemProvider(RUST, {
      // LSP counts kinds from 1, and VS Code from 0.
      provideCompletionItems: (d, p, t) => ask('textDocument/completion', at(d, p), t, (r) => new vscode.CompletionList(
        r.items.map(completion), r.isIncomplete)),
    }, ...caps.completionProvider.triggerCharacters),
    caps.signatureHelpProvider && l.registerSignatureHelpProvider(RUST, {
      provideSignatureHelp: (d, p, t, c) => ask('textDocument/signatureHelp', at(d, p), t,
        (r) => Object.assign(new vscode.SignatureHelp(), r, { signatures: r.signatures.map(signature) }),
        c.triggerKind !== vscode.SignatureHelpTriggerKind.Invoke),
    }, ...caps.signatureHelpProvider.triggerCharacters),
    caps.hoverProvider && l.registerHoverProvider(RUST, {
      provideHover: (d, p, t) => ask('textDocument/hover', at(d, p), t,
        (r) => new vscode.Hover(new vscode.MarkdownString(r.contents.value), r.range && range(r.range))),
    }),
    caps.inlayHintProvider && l.registerInlayHintsProvider(RUST, {
      onDidChangeInlayHints: hinted.event,
      provideInlayHints: (d, r, t) =>
        ask('textDocument/inlayHint', { ...document(d), range: span(r) }, t, (hints) => hints.map(hint), true),
    }),
    caps.codeLensProvider && l.registerCodeLensProvider(RUST, {
      onDidChangeCodeLenses: lensed.event,
      // With no answer, the lenses that VS Code shows stay until the next request. No line then moves while a check runs.
      provideCodeLenses: async (d, t) => await ask('textDocument/codeLens', document(d), t,
        (r) => r.map((lens) => new vscode.CodeLens(range(lens.range), lens.command)), true)
        ?? new Promise((resolve) => t.onCancellationRequested(() => resolve(undefined))),
    }),
    caps.renameProvider && l.registerRenameProvider(RUST, {
      prepareRename: (d, p, t) => rename('textDocument/prepareRename', at(d, p), t, range),
      provideRenameEdits: (d, p, newName, t) => rename('textDocument/rename', { ...at(d, p), newName }, t, changes),
    }),
    caps.workspaceSymbolProvider && l.registerWorkspaceSymbolProvider({
      provideWorkspaceSymbols: (query, t) => ask('workspace/symbol', { query }, t,
        (r) => r.map((s) => new vscode.SymbolInformation(s.name, s.kind - 1, s.containerName ?? '', location(s.location)))),
    }),
    caps.documentSymbolProvider && l.registerDocumentSymbolProvider(RUST, {
      provideDocumentSymbols: (d, t) => ask('textDocument/documentSymbol', document(d), t,
        (r) => r.map((s) => new vscode.DocumentSymbol(s.name, '', s.kind - 1, range(s.range), range(s.selectionRange)))),
    }),
    caps.foldingRangeProvider && l.registerFoldingRangeProvider(RUST, {
      provideFoldingRanges: (d, _, t) => ask('textDocument/foldingRange', document(d), t,
        (r) => r.map((f) => new vscode.FoldingRange(f.startLine, f.endLine))),
    }),
    caps.selectionRangeProvider && l.registerSelectionRangeProvider(RUST, {
      provideSelectionRanges: (d, ps, t) =>
        ask('textDocument/selectionRange', { ...document(d), positions: ps.map(point) }, t, (r) => r.map(selection)),
    }),
    caps.documentFormattingProvider && l.registerDocumentFormattingEditProvider(RUST, {
      provideDocumentFormattingEdits: (d, o, t) => format('formatting', document(d), o, t),
    }),
    caps.documentRangeFormattingProvider && l.registerDocumentRangeFormattingEditProvider(RUST, {
      provideDocumentRangeFormattingEdits: (d, r, o, t) => format('rangeFormatting', { ...document(d), range: span(r) }, o, t),
    }),
    caps.semanticTokensProvider && l.registerDocumentSemanticTokensProvider(RUST, {
      provideDocumentSemanticTokens: (d, t) => ask('textDocument/semanticTokens/full', document(d), t,
        (r) => new vscode.SemanticTokens(new Uint32Array(r.data))),
    }, new vscode.SemanticTokensLegend(caps.semanticTokensProvider.legend.tokenTypes, caps.semanticTokensProvider.legend.tokenModifiers)),
    caps.codeActionProvider && l.registerCodeActionsProvider(RUST, {
      provideCodeActions: (d, r, _, t) => ask('textDocument/codeAction',
        { ...document(d), range: span(r), context: { diagnostics: [] } }, t,
        // Each edit names the version of its bytes. A newer version refuses it.
        (actions) => actions.flatMap(({ title, edit: { documentChanges: [change] } }) => {
          if (change.textDocument.version !== d.version) return [];
          const action = new vscode.CodeAction(title, vscode.CodeActionKind.QuickFix);
          action.edit = new vscode.WorkspaceEdit();
          action.edit.set(vscode.Uri.parse(change.textDocument.uri), change.edits.map(edit));
          return [action];
        })),
    }),
  ];
  context.subscriptions.push(...providers.filter(Boolean));
}

function opened(d) {
  if (d.languageId !== 'rust' || d.uri.scheme !== 'file') return;
  const conn = connect();
  const uri = d.uri.toString();
  if (!conn || conn.open.has(uri)) return;
  conn.open.add(uri);
  conn.notify('textDocument/didOpen', { textDocument: { uri, languageId: 'rust', version: d.version, text: d.getText() } });
}

const tracked = (d) => (server?.open.has(d.uri.toString()) ? server : null);

function stop() {
  const conn = server;
  server = null;
  lists.clear();
  progress.hide();
  if (!conn) return Promise.resolve();
  const done = conn.request('shutdown', null).then(() => conn.notify('exit'), () => {});
  // A server that does not answer in two seconds stops.
  const late = new Promise((resolve) => setTimeout(resolve, 2000));
  return Promise.race([done, late]).then(() => setTimeout(() => conn.child.kill(), 2000));
}

function activate(extension) {
  context = extension;
  hinted = new vscode.EventEmitter();
  lensed = new vscode.EventEmitter();
  output = vscode.window.createOutputChannel('Subrosa Rust');
  lists = vscode.languages.createDiagnosticCollection('sr');
  progress = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left);
  progress.text = '$(sync~spin) sr check';
  const watcher = vscode.workspace.createFileSystemWatcher(WATCHED);
  const watched = (type) => (uri) => server?.notify('workspace/didChangeWatchedFiles', { changes: [{ uri: uri.toString(), type }] });
  const w = vscode.workspace;
  context.subscriptions.push(output, hinted, lensed, lists, progress, watcher,
    vscode.commands.registerCommand('subrosa.run', run),
    watcher.onDidCreate(watched(1)), watcher.onDidChange(watched(2)), watcher.onDidDelete(watched(3)),
    w.onDidOpenTextDocument(opened),
    w.onDidChangeTextDocument(({ document: d, contentChanges }) => {
      if (contentChanges.length === 0) return;
      const changes = contentChanges.map((c) => ({ range: span(c.range), text: c.text }));
      tracked(d)?.notify('textDocument/didChange', { textDocument: { uri: d.uri.toString(), version: d.version }, contentChanges: changes });
    }),
    w.onDidSaveTextDocument((d) => tracked(d)?.notify('textDocument/didSave', document(d))),
    w.onDidCloseTextDocument((d) => {
      const conn = tracked(d);
      conn?.open.delete(d.uri.toString());
      conn?.notify('textDocument/didClose', document(d));
    }),
    w.onDidChangeConfiguration((event) => {
      if (!event.affectsConfiguration('subrosa.rust.provider') && !event.affectsConfiguration('subrosa.rust.server.path')) return;
      stop();
      warned = false;
      w.textDocuments.forEach(opened);
    }));
  w.textDocuments.forEach(opened);
}

module.exports = { activate, deactivate: stop };
