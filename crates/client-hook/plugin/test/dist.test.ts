import { expect, test } from 'bun:test';

/** The DLL contains `dist/carousel.js`: `bun run build` after every change of `src`. */
test('the built plugin is that of its sources', async () => {
  const dir = `${import.meta.dir}/..`;
  const built = await Bun.build({ entrypoints: [`${dir}/src/index.ts`], target: 'browser', format: 'iife', root: dir });
  const code = (text: string) => text.replaceAll('\r\n', '\n').trim();
  expect(code(await built.outputs[0].text())).toBe(code(await Bun.file(`${dir}/dist/carousel.js`).text()));
});
