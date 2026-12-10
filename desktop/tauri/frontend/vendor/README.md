# Web Awesome desktop controls

`web-awesome.js` bundles the button and badge components from Web Awesome 3.15.0. It registers both elements in the browser and uses Web Awesome's system icon library. The desktop app packages this JavaScript with its other frontend assets. See [third-party notices](web-awesome.LICENSES.txt) for the bundled licenses.

## Regenerate

Install the pinned packages in a temporary npm project.

```text
npm install --save-exact @awesome.me/webawesome@3.15.0 esbuild@0.28.2 lit@3.3.3 @lit/reactive-element@2.1.2 lit-element@4.2.2 lit-html@3.3.3 @shoelace-style/localize@3.2.3
```

Create `entry.mjs` in that project.

```js
import '@awesome.me/webawesome/dist/components/button/button.js';
import '@awesome.me/webawesome/dist/components/badge/badge.js';
import { unregisterIconLibrary } from '@awesome.me/webawesome/dist/components/icon/library.js';

unregisterIconLibrary('default');
```

Build the bundle, then copy it into this folder.

```text
npx esbuild entry.mjs --bundle --format=esm --platform=browser --target=es2022 --minify --legal-comments=eof --metafile=meta.json --outfile=web-awesome.js
```

Refresh `web-awesome.LICENSES.txt` from the installed packages that contribute bytes to the bundle, as reported by `meta.json`.
