# Concurrent worktrees

Use one checkout for compatible requests against stable files. Isolate competing edits in separate Git worktrees.

1. Record the starting commit and absolute path for each agent. Keep independent outputs and a shared machine store.
2. Run each [request](build-inputs.md) in its assigned directory. Match compiler, target, features and flags where possible.
   Matching actions can share work. Resource limits can still delay a command.
   If you interrupt `sr build` or `sr check`, discard its partial output.
   A running build script can finish for a waiting command with the same workspace, store, invocation and environment.
   Each command checks the result against its own inputs. Private edits cannot keep a saved build running.
3. Keep records per command. Match artifact paths and [test identities](test.md) before comparing results.
   A saved pass serves each worktree. A test that reads its working directory, its program path or an absolute path of
   its checkout runs again in another one. On Windows, each test does.
4. A `waiting` record with `code="SR5029"` is progress. Keep reading the original request.
   If `SR0013` reports no free memory credits, retry after other work finishes.
   Report a blocked request separately from a failed test.
5. On `SR5032`, another write changed an input. Discard the result. Retry when the named file is stable.
6. Compare each diff with the common base. Check the selected change again after integration.
