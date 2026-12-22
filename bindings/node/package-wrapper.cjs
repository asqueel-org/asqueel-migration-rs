// Stage the published manifest independently from npm ci's development lock.
const fs = require('node:fs');
const path = require('node:path');
const manifest = require('./package.json');
const dest = process.argv[2];
fs.mkdirSync(dest);
manifest.optionalDependencies = {};
for (const platform of ['darwin-arm64', 'linux-x64-gnu']) {
  const pkg = require('./npm/' + platform + '/package.json');
  if (pkg.name !== manifest.name + '-' + platform || pkg.version !== manifest.version) {
    throw new Error('Platform package mismatch for ' + platform);
  }
  manifest.optionalDependencies[pkg.name] = pkg.version;
}
for (const file of [...manifest.files, 'README.md']) {
  fs.copyFileSync(path.join(__dirname, file), path.join(dest, file));
}
fs.writeFileSync(path.join(dest, 'package.json'), JSON.stringify(manifest, null, 2) + '\n');
