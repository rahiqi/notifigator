import { resolve, join } from "node:path";

const source = process.env.EITAABUN_SOURCE;
if (!source) throw new Error("Set EITAABUN_SOURCE to the pinned EitaaBun checkout");
const result = await Bun.build({
  entrypoints: ["worker.ts"],
  outdir: process.env.EITAA_BUILD_DIR || "dist",
  target: "bun",
  plugins: [{
    name: "eitaabun",
    setup(builder) {
      builder.onResolve({ filter: /^eitaabun\// }, ({path}) => ({
        path: resolve(source, "src", path.slice("eitaabun/".length)),
      }));
      builder.onResolve({ filter: /^jsbn$/ }, () => ({
        path: require.resolve("jsbn", {paths: [import.meta.dir]}),
      }));
      builder.onResolve({ filter: /^node-fetch$/ }, () => ({
        path: join(import.meta.dir, "transport.ts"),
      }));
    },
  }],
});
if (!result.success) throw new AggregateError(result.logs, "Eitaa worker build failed");
