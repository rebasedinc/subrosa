# Work in parallel

Run commands in one checkout when everyone can use the same files.
If writers need different versions, give each a separate Git worktree.

## One checkout, three terminals

Start each command in its own terminal at the same workspace root.
Replace `greet`, `welcome` and `handles_name` with your packages and test.

| Terminal | Task | Command |
| --- | --- | --- |
| 1 | Check the library | `sr check --locked -p greet` |
| 2 | Reproduce a failure | `sr test --locked -p greet handles_name` |
| 3 | Build the program | `sr build --locked -p welcome` |

Subrosa can compile a shared dependency once while another command waits for the result.
Independent work can run while CPU and memory are available.

| What you see | What to do |
| --- | --- |
| Waiting for CPU or memory | Leave the command running. It continues when capacity returns. |
| `SR0013` about memory credits | Let other work finish before you try again. |

## Can I cancel one command?

Press Ctrl-C in the terminal that runs the unwanted build or check.
A build script can finish for another command that already waits for the same work.
Read the result in that command's terminal. If the last command stops, Subrosa stops the script.

## What does `SR5032` mean?

A file changed while the command used it. Discard that command's result.
Wait until the named file is stable. Repeat the command.

## Three approaches to one fix

1. Commit the starting point. From the same checkout, create three worktrees at that commit.

   ```sh
   git worktree add -b idea-a ../idea-a HEAD
   git worktree add -b idea-b ../idea-b HEAD
   git worktree add -b idea-c ../idea-c HEAD
   ```

2. Give each agent one absolute worktree path and the same failing test.
   Share the default store. Keep worktree outputs separate.
3. Ask each agent for its diff, command, exit status and named test results.
   Compare the fixes with the same test. Run the full checks on the change you keep.

## What carries over?

If each agent edits `welcome` but leaves `greet` unchanged, each build can reuse `greet`.
Each build can compile its own version of `welcome`.

Separate projects can also share compatible outputs.
A different compiler, target, feature, flag or input can force a new compile.
Each worktree reuses a test pass, unless the test finds where its checkout is, such as by its working directory.
On Windows, each test runs once in each worktree.

[See what ran](explain-a-build.md) · [Check on save in Zed](zed.md)
