import type { Plugin } from "vite";

/** Muxel is also sold under a commercial licence, so nothing else may be bundled. */
const PERMISSIVE = /^(MIT|ISC|0BSD|BSD-2-Clause|BSD-3-Clause)$/;

/** The folder of the package that a file belongs to. */
const PACKAGE = /^.*\/node_modules\/(?:@[^/]+\/)?[^/]+(?=\/)/;

/**
 * Writes `licenses.txt`: the packages that are in the page, with their licences. Vite's
 * own `build.license` leaves out Tailwind, which only makes styles, and what a file says
 * at its top about code from others.
 */
export function licenses(): Plugin {
  let root = "";
  return {
    name: "licenses",
    configResolved: (config) => void (root = config.root),
    async generateBundle(_, bundle) {
      const read = (path: string): Promise<string> => this.fs.readFile(path, { encoding: "utf8" });
      const notices = new Map([[`${root}/node_modules/tailwindcss`, new Set<string>()]]);
      for (const part of Object.values(bundle)) {
        for (const id of part.type === "chunk" ? part.moduleIds : []) {
          const folder = PACKAGE.exec(id)?.[0];
          if (!folder) continue;
          const found = notices.get(folder) ?? new Set();
          notices.set(folder, found);
          const comments = (await read(id.replace(/\?.*/, ""))).match(/\/\*[^]*?\*\//g) ?? [];
          for (const comment of comments) if (/copyright/i.test(comment)) found.add(plain(comment));
        }
      }

      const packages = new Map<string, string[]>();
      for (const [folder, found] of notices) {
        const { name, version, license } = JSON.parse(await read(`${folder}/package.json`));
        const file = (await this.fs.readdir(folder)).find((file) => /^licen[cs]e/i.test(file));
        if (!file || !PERMISSIVE.test(license)) this.error(`${name} has no permissive licence: ${license}, ${file}`);
        const text = [(await read(`${folder}/${file}`)).replaceAll("\r", "").trim(), ...[...found].sort()].join("\n\n");
        packages.set(text, [...(packages.get(text) ?? []), `${name} ${version}`].sort());
      }
      const parts = [...packages].map(([text, names]) => `${names.join("\n")}\n\n${text}\n`).sort();
      const line = `\n${"-".repeat(80)}\n\n`;
      const source = ["muxel's web panel contains this software:\n", ...parts].join(line);
      this.emitFile({ type: "asset", fileName: "licenses.txt", source });
    },
  };
}

/** What a comment says, without its stars and lines. */
const plain = (comment: string): string =>
  comment
    .slice(2, -2)
    .split("\n")
    .map((line) => line.replace(/^\s*[*!]+ ?|-{5,}/g, "").trimEnd())
    .join("\n")
    .trim();
