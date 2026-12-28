// Runs the command lines read from stdin (a JSON array of argv arrays) a few at a time and
// prints their output in the order given. compare.js calls it so that the one program per
// file it asks of tsox does not run one after another.
const { execFile } = require("child_process");
const os = require("os");
const fs = require("fs");

const commands = JSON.parse(fs.readFileSync(0, "utf8"));
const outputs = new Array(commands.length);
let next = 0;
let done = 0;

function start() {
  if (next >= commands.length) return;
  const i = next++;
  const [bin, ...args] = commands[i];
  execFile(bin, args, { maxBuffer: 1 << 28 }, (error, stdout) => {
    // Exit 1 means type errors were found. A signal, or a failure that printed nothing,
    // is a crash.
    if (error && (error.signal || (error.code !== 1 && !stdout))) {
      process.stderr.write(`error: ${args.join(" ")}: ${error.signal || error.code}\n`);
      process.exit(2);
    }
    outputs[i] = stdout;
    // Written while the process is still running: a write from an exit handler to a pipe
    // is cut off after the first 64 KiB.
    if (++done === commands.length) process.stdout.write(outputs.join("\n"));
    else start();
  });
}

for (let i = 0; i < os.availableParallelism(); i++) start();
