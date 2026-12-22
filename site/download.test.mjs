// node --test 'site/*.test.mjs'  (runs in CI's "site" job)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { detectOS, pickAssets, linksFor, versionOf, sizeText, safeUrl } = require('./download.js');

const UA = {
  mac: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15',
  win: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0 Safari/537.36',
  linux: 'Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0',
  android: 'Mozilla/5.0 (Linux; Android 16; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0 Mobile Safari/537.36',
  iphone: 'Mozilla/5.0 (iPhone; CPU iPhone OS 26_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1',
  chromebook: 'Mozilla/5.0 (X11; CrOS x86_64 16181.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0 Safari/537.36',
};

test('detects each system from its user agent', () => {
  assert.equal(detectOS({ userAgent: UA.mac, platform: 'MacIntel', maxTouchPoints: 0 }), 'mac');
  assert.equal(detectOS({ userAgent: UA.win, platform: 'Win32' }), 'windows');
  assert.equal(detectOS({ userAgent: UA.linux, platform: 'Linux x86_64' }), 'linux');
  assert.equal(detectOS({ userAgent: UA.android, platform: 'Linux armv81' }), 'android');
  assert.equal(detectOS({ userAgent: UA.iphone, platform: 'iPhone' }), 'ios');
  assert.equal(detectOS({ userAgent: UA.chromebook, platform: 'Linux x86_64' }), 'chromeos');
  assert.equal(detectOS({ userAgent: '', platform: '' }), 'unknown');
});

test('an iPad asking for the desktop site is still an iPad', () => {
  assert.equal(detectOS({ userAgent: UA.mac, platform: 'MacIntel', maxTouchPoints: 5 }), 'ios');
});

test('client hints win over a frozen user agent', () => {
  assert.equal(detectOS({ userAgent: UA.win, userAgentData: { platform: 'Linux' } }), 'linux');
  assert.equal(detectOS({ userAgent: UA.android, userAgentData: { platform: 'Android' } }), 'android');
});

const ASSETS = [
  'Ferry-1.1.0.zip', 'appcast.xml', 'Ferry_1.1.0_x64-setup.exe', 'Ferry_1.1.0_x64_en-US.msi',
  'Ferry_1.1.0_amd64.AppImage', 'Ferry_1.1.0_amd64.deb', 'Ferry.flatpak',
  'app-full-release.apk', 'app-play-release.apk', 'app-play-release.aab',
].map((name, i) => ({ name, browser_download_url: `https://github.com/A3In1/ferry/releases/download/v1.1.0/${name}`, size: 1e6 * (i + 1) }));

test('picks the right file for each platform', () => {
  const a = pickAssets(ASSETS);
  assert.equal(a.mac.name, 'Ferry-1.1.0.zip');
  assert.equal(a.windowsSetup.name, 'Ferry_1.1.0_x64-setup.exe');
  assert.equal(a.windowsMsi.name, 'Ferry_1.1.0_x64_en-US.msi');
  assert.equal(a.appImage.name, 'Ferry_1.1.0_amd64.AppImage');
  assert.equal(a.deb.name, 'Ferry_1.1.0_amd64.deb');
  assert.equal(a.flatpak.name, 'Ferry.flatpak');
  assert.equal(a.apk.name, 'app-full-release.apk');
});

test('an unsigned APK is not offered', () => {
  const a = pickAssets([{ name: 'app-full-release-unsigned.apk', browser_download_url: 'https://github.com/x' }]);
  assert.equal(a.apk, null);
});

test('main link per platform, with the release page when a file is missing', () => {
  const release = { tag_name: 'v1.1.0', html_url: 'https://github.com/A3In1/ferry/releases/tag/v1.1.0', assets: ASSETS };
  const l = linksFor(release);
  assert.equal(l.mac[0].label, 'Download for Mac');
  assert.match(l.windows[0].url, /-setup\.exe$/);
  assert.equal(l.windows.length, 2);
  assert.equal(l.linux.length, 3);
  assert.match(l.android[0].url, /full-release\.apk$/);
  assert.equal(l.ios[0].url, null);

  const bare = linksFor({ tag_name: 'v1.1.0', html_url: release.html_url, assets: [] });
  assert.equal(bare.mac[0].url, release.html_url);
  assert.equal(linksFor(null).linux[0].url, 'https://github.com/A3In1/ferry/releases/latest');
});

test('version and size text', () => {
  assert.equal(versionOf({ tag_name: 'v1.2.3' }), '1.2.3');
  assert.equal(versionOf({ tag_name: '1.2.3' }), '1.2.3');
  assert.equal(versionOf({ tag_name: 'v1.2.3-beta' }), null);
  assert.equal(versionOf(null), null);
  assert.equal(sizeText(23_400_000), '23 MB');
  assert.equal(sizeText(0), '');
});

test('only GitHub and store links are shown', () => {
  assert.ok(safeUrl('https://github.com/A3In1/ferry/releases/download/v1/Ferry.zip'));
  assert.ok(safeUrl('https://play.google.com/store/apps/details?id=dev.ferry.android'));
  assert.ok(!safeUrl('http://github.com/A3In1/ferry'));
  assert.ok(!safeUrl('https://example.com/Ferry.zip'));
  assert.ok(!safeUrl('javascript:alert(1)'));
});

test('an iPhone visitor is sent to the computer downloads while the app is not out', () => {
  const { heroFor: hero, linksFor: links } = require('./download.js');
  const h = hero('ios', links(null));
  assert.equal(h.main[0].url, '#all');
  assert.match(h.note, /App Store/);
  assert.match(hero('mac', links(null)).main[0].url, /releases/);
  assert.equal(hero('unknown', links(null)).main[0].url, '#all');
});

test("the visitor's own system comes first in the downloads list", () => {
  const { orderFor } = require('./download.js');
  assert.deepEqual(orderFor('linux'), ['linux', 'mac', 'windows', 'android', 'ios']);
  assert.deepEqual(orderFor('unknown'), ['mac', 'windows', 'linux', 'android', 'ios']);
});
