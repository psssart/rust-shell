# rust-shell

A small Unix shell written in Rust, made as homework for ITS8020. It feels a lot like bash, just with fewer features.

It can run programs, pipe and chain them, redirect output, expand `~`, `.` and `*`, and keep jobs in the background. At the prompt you also get history, Tab completion and syntax highlighting.

## Run it

You need Linux (or WSL) and a recent Rust toolchain (1.88 or newer).

```sh
git clone https://github.com/psssart/rust-shell.git
cd rust-shell
cargo run
```

Type `exit` or press Ctrl+D to leave.

You can also feed it a script through stdin:

```sh
printf 'echo hello | tr a-z A-Z\nexit 3\n' | cargo run -q
```

## Things to try

Run these from the project folder, inside the shell.

```sh
# moving around
pwd
ls -l
cd src
cd -

# expansion
echo ~
echo src/*.rs

# pipes and chaining
ls src | grep rs | wc -l
false || echo "that failed" && echo "but we go on"

# redirects
ls /nope > /tmp/out.txt 2>&1
echo "one more line" >> /tmp/out.txt
cat < /tmp/out.txt

# aliases
alias ll='ls -l'
ll src

# variables
NAME=world
echo "hello $NAME"
export GREETING=hi
sh -c 'echo $GREETING'
echo $?

# background jobs
sleep 10 &
jobs
fg
```

Built-in commands: `alias`, `cd`, `exit`, `export`, `fg`, `jobs`, `ls` (`-a`, `-l`), `pwd`, `unset`, `wait`. Everything else is looked up in `PATH`.

Not supported: Ctrl+Z and `bg`.

## Tests

```sh
cargo test
```

The integration tests run the compiled binary. To try them on another shell, set `SHELL_BIN`:

```sh
SHELL_BIN=/bin/bash cargo test --test integration
```

A couple of tests fail on bash, which is expected: it doesn't expand `.` or use aliases in scripts.

## License

MIT
