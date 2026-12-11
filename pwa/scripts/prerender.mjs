import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { build } from 'vite';

const isSingleFile = process.env.BUILD_SINGLEFILE === '1';
const outDir = path.resolve(isSingleFile ? 'dist-single' : 'dist');
const ssrOutDir = path.resolve('.ssr-temp');

async function prerender() {
  await build({
    configFile: path.resolve('vite.config.ts'),
    logLevel: 'silent',
    build: {
      ssr: path.resolve('src/entry-server.tsx'),
      outDir: ssrOutDir,
      emptyOutDir: true,
      rollupOptions: {
        output: {
          format: 'esm',
        },
      },
    },
  });

  const serverEntry = pathToFileURL(path.join(ssrOutDir, 'entry-server.js')).href;
  const { render } = await import(serverEntry);
  const { html, emotionCss } = render();

  const indexPath = path.join(outDir, 'index.html');
  let template = fs.readFileSync(indexPath, 'utf-8');
  template = template.replace('<!--ssr-head-->', emotionCss);
  template = template.replace('<!--ssr-html-->', html);
  fs.writeFileSync(indexPath, template, 'utf-8');

  fs.rmSync(ssrOutDir, { recursive: true, force: true });
  console.log(
    `[prerender] Injected pre-hydrated HTML (${html.length} chars) + critical Emotion CSS (${emotionCss.length} chars) into ${path.relative(process.cwd(), indexPath)}`,
  );
}

prerender().catch((err) => {
  console.error('[prerender] failed:', err);
  process.exit(1);
});
