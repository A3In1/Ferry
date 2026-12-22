// Ferry's landing page: works out the visitor's system, then offers the matching download from the newest
// published GitHub release. Everything here is plain functions so site/download.test.mjs can run them in Node.
(function (root) {
  'use strict';

  const REPO = 'A3In1/ferry';
  const RELEASES = `https://github.com/${REPO}/releases`;
  const LATEST_API = `https://api.github.com/repos/${REPO}/releases/latest`;
  // Fill these in once the apps are listed; until then Android gets the APK and iPhone says it isn't out yet.
  const PLAY_URL = null; // e.g. https://play.google.com/store/apps/details?id=dev.ferry.android
  const APP_STORE_URL = null; // e.g. https://apps.apple.com/app/id…

  const PLATFORMS = {
    mac: { name: 'Mac', needs: 'macOS 15 or later, Apple silicon' },
    windows: { name: 'Windows', needs: '64-bit Windows 10 or 11' },
    linux: { name: 'Linux', needs: '64-bit, with a desktop that shows tray icons' },
    android: { name: 'Android', needs: 'Android 10 or later' },
    ios: { name: 'iPhone and iPad', needs: 'iOS and iPadOS 26 or later' },
  };

  /** 'mac' | 'windows' | 'linux' | 'android' | 'ios' | 'chromeos' | 'unknown' from a navigator-like object. */
  function detectOS(nav) {
    const ua = (nav && nav.userAgent) || '';
    // Client hints name the system plainly where the browser has them; otherwise the user agent and platform.
    const hinted = nav && nav.userAgentData && nav.userAgentData.platform;
    const all = hinted || `${(nav && nav.platform) || ''} ${ua}`;
    // Android before Linux: Android's user agent says "Linux" too.
    if (/android/i.test(all)) return 'android';
    if (/iPhone|iPad|iPod/.test(all)) return 'ios';
    if (/CrOS|Chrome OS/i.test(all)) return 'chromeos';
    // iPadOS asks for desktop sites by default and then reports a Mac; a Mac has no touch screen.
    if (/Mac/i.test(all)) return nav.maxTouchPoints > 1 ? 'ios' : 'mac';
    if (/Win/i.test(all)) return 'windows';
    if (/Linux|X11|BSD/i.test(all)) return 'linux';
    return 'unknown';
  }

  /** Picks each platform's file out of a GitHub release's assets (names as release.yml produces them). */
  function pickAssets(assets) {
    const find = (re) => {
      const a = (assets || []).find((x) => x && typeof x.name === 'string' && re.test(x.name));
      return a ? { name: a.name, url: a.browser_download_url, size: a.size } : null;
    };
    return {
      mac: find(/^Ferry-[0-9][^/]*\.zip$/i),
      windowsSetup: find(/-setup\.exe$/i),
      windowsMsi: find(/\.msi$/i),
      appImage: find(/\.AppImage$/i),
      deb: find(/\.deb$/i),
      flatpak: find(/\.flatpak$/i),
      // only a signed APK installs; release.yml leaves "-unsigned" in the name when there's no key
      apk: find(/full-release\.apk$/i),
    };
  }

  /** The download links to offer for each platform: [{label, url, note}], the first being the main one. */
  function linksFor(release) {
    const a = pickAssets(release && release.assets);
    const fallback = release && typeof release.html_url === 'string' ? release.html_url : `${RELEASES}/latest`;
    const file = (asset, label) => asset && { label, url: asset.url, size: asset.size };
    const or = (list, label) => {
      const got = list.filter(Boolean);
      return got.length ? got : [{ label, url: fallback }];
    };
    return {
      mac: or([file(a.mac, 'Download for Mac')], 'Get Ferry for Mac'),
      windows: or([file(a.windowsSetup, 'Download for Windows'), file(a.windowsMsi, 'Windows installer (MSI)')],
        'Get Ferry for Windows'),
      linux: or([file(a.appImage, 'Download AppImage'), file(a.deb, 'Debian and Ubuntu (.deb)'),
        file(a.flatpak, 'Flatpak bundle')], 'Get Ferry for Linux'),
      android: PLAY_URL
        ? [{ label: 'Get it on Google Play', url: PLAY_URL }, file(a.apk, 'Download the APK')].filter(Boolean)
        : or([file(a.apk, 'Download for Android (APK)')], 'Get Ferry for Android'),
      ios: APP_STORE_URL
        ? [{ label: 'Download on the App Store', url: APP_STORE_URL }]
        : [{ label: 'Not on the App Store yet', url: null }],
    };
  }

  /** "v1.2.0" → "1.2.0"; anything that isn't a plain version gives null. */
  function versionOf(release) {
    const tag = release && typeof release.tag_name === 'string' ? release.tag_name : '';
    const m = /^v?(\d+\.\d+\.\d+)$/.exec(tag.trim());
    return m ? m[1] : null;
  }

  function sizeText(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return '';
    return bytes >= 1e6 ? `${(bytes / 1e6).toFixed(0)} MB` : `${Math.max(1, Math.round(bytes / 1e3))} KB`;
  }

  /** Only links to GitHub or the two stores are ever put on the page. */
  function safeUrl(url) {
    try {
      const u = new URL(url);
      return u.protocol === 'https:' &&
        ['github.com', 'objects.githubusercontent.com', 'play.google.com', 'apps.apple.com'].includes(u.hostname);
    } catch {
      return false;
    }
  }

  // ---- the page ----

  function el(tag, props, children) {
    const n = document.createElement(tag);
    Object.assign(n, props || {});
    for (const c of [].concat(children || [])) n.append(c);
    return n;
  }

  function linkNode(link, cls) {
    if (!link.url || !safeUrl(link.url)) {
      return el('span', { className: `${cls} unavailable`, textContent: link.label });
    }
    const size = sizeText(link.size);
    return el('a', { className: cls, href: link.url, rel: 'noopener' },
      [link.label].concat(size ? [el('span', { className: 'size', textContent: size })] : []));
  }

  function render(os, release, failed) {
    const links = linksFor(release);
    const version = versionOf(release);
    const hero = document.getElementById('get');
    const note = document.getElementById('getNote');
    hero.replaceChildren();

    if (PLATFORMS[os]) {
      const [main, ...more] = links[os];
      hero.append(linkNode(main, 'button primary'));
      for (const m of more) hero.append(linkNode(m, 'button'));
      note.textContent = `${PLATFORMS[os].needs}.` + (version && main.url ? ` Version ${version}.` : '');
    } else {
      hero.append(el('a', { className: 'button primary', href: '#all', textContent: 'Choose your system' }));
      note.textContent = os === 'chromeos'
        ? 'On a Chromebook, the Android app works where Google Play is turned on.'
        : "We couldn't tell which system you're on.";
    }
    if (!release && !failed) note.textContent += ' The first release isn’t out yet, so the links go to the releases page.';

    const grid = document.getElementById('platforms');
    grid.replaceChildren();
    for (const key of ['mac', 'windows', 'linux', 'android', 'ios']) {
      const card = el('div', { className: `platform${key === os ? ' current' : ''}`, id: `p-${key}` }, [
        el('h3', { textContent: PLATFORMS[key].name }),
        el('p', { className: 'muted', textContent: PLATFORMS[key].needs }),
      ]);
      for (const [i, l] of links[key].entries()) card.append(linkNode(l, i === 0 ? 'button' : 'link'));
      grid.append(card);
    }
    document.getElementById('latest').textContent = version
      ? `The newest version is ${version}.`
      : 'You’ll see the newest version number here once a release is out.';
  }

  async function start() {
    const os = detectOS(navigator);
    document.documentElement.dataset.os = os;
    render(os, null, true); // links to the releases page straight away; replaced once GitHub answers
    try {
      const r = await fetch(LATEST_API, { headers: { Accept: 'application/vnd.github+json' } });
      if (r.status === 404) return render(os, null, false); // no published release yet
      if (!r.ok) throw new Error(`HTTP ${r.status}`);
      render(os, await r.json(), false);
    } catch (e) {
      console.warn('Ferry: could not read the latest release', e); // rate limit or offline: keep the fallback
    }
  }

  const api = { detectOS, pickAssets, linksFor, versionOf, sizeText, safeUrl, RELEASES };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else {
    root.FerryDownload = api;
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
    else start();
  }
})(typeof window !== 'undefined' ? window : globalThis);
