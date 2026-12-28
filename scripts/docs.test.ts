import { describe, expect, test } from "bun:test";
import { checkExample, checkMarkdown, commandPage, type Reference } from "./docs";

const ref: Reference = {
  help: "Usage:\n  helda status\n  helda ls\n  helda do <command> [args]\n  helda commands\n  helda --skill\n  helda --version\n",
  commands: [{ name: "pane.split", about: "Split a pane.", args: [{ name: "direction", required: true }] }],
};

describe("CLI examples", () => {
  test("validates commands and named arguments without executing examples", () => {
    for (const source of ["helda", "helda ls", "helda --help", "helda --skill", "helda do pane.split --direction right", `helda do pane.split '{"direction":"right"}'`]) {
      expect(checkExample(source, ref)).toEqual([]);
    }
    expect(checkExample("helda wat", ref)).toEqual(["unknown command or flag: wat"]);
    expect(checkExample("helda ls && helda wat", ref)).toEqual(["unknown command or flag: wat"]);
    expect(checkExample("helda --wat", ref)).toHaveLength(1);
    expect(checkExample("helda ls --wat", ref)).toHaveLength(1);
    expect(checkExample("helda do pane.wat", ref)).toHaveLength(1);
    expect(checkExample("helda do pane.split --wat right", ref)).toHaveLength(1);
    expect(checkExample("helda do pane.split --direction=right", ref)).toContain("unknown flag for do: --direction=right");
    expect(checkExample("helda do pane.split --direction='right'", ref)).toContain("unknown flag for do: --direction=right");
    expect(checkExample('helda ls "--wat"', ref)).toEqual(["unknown flag for ls: --wat"]);
    expect(checkExample('helda do pane.split "--wat" right', ref)).toEqual(["unknown flag for do: --wat"]);
    expect(checkExample('helda do pane.split "--direction" "right"', ref)).toEqual([]);
    expect(checkExample("helda do pane.split --direction", ref)).toEqual(["missing value for --direction"]);
  });

  test("ignores flags inside quotes and comments, and other programs", () => {
    expect(checkExample(`helda do pane.split --direction '--not-a-flag' # --comment`, ref)).toEqual([]);
    expect(checkExample("curl --not-our-flag https://example.org", ref)).toEqual([]);
    expect(checkExample("helda ls | other --not-our-flag", ref)).toEqual([]);
    expect(checkExample("helda do pane.split --direction helda", ref)).toEqual([]);
  });

  test("reports inline and fenced examples with file and line", () => {
    expect(checkMarkdown("README.md", "Text `helda wat`.\n\n```sh\nhelda ls --wat\n```", ref)).toEqual([
      "README.md:1: unknown command or flag: wat",
      "README.md:4: unknown flag for ls: --wat",
    ]);
    expect(checkMarkdown("docs/example.md", "~~~sh\nhelda do pane.split \\\n  --wat right\n~~~", ref)).toEqual(["docs/example.md:2: unknown flag for do: --wat"]);
    expect(checkMarkdown("README.md", "Plain prose helda wat is not code.", ref)).toEqual([]);
  });
});

test("command reference comes from the catalog", () => {
  const page = commandPage(ref.commands);
  expect(page).toContain("## `pane.split`");
  expect(page).toContain("| `direction` | yes |");
  expect(page).toContain("Split a pane.");
  expect(checkMarkdown("docs/commands.md", page, ref)).toEqual([]);
});

