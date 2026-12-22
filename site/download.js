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

  /** A download button: the label, and the file size under it when GitHub gives one. */
  function buttonNode(link, cls) {
    if (!link.url || !safeUrl(link.url)) return el('span', { className: 'soon', textContent: link.label });
    const size = sizeText(link.size);
    return el('a', { className: cls, href: link.url, rel: 'noopener' },
      [el('span', { textContent: link.label })].concat(size ? [el('span', { className: 'size', textContent: size })] : []));
  }

  /** A smaller text link for a system's other files, with the size in brackets. */
  function linkNode(link) {
    if (!link.url || !safeUrl(link.url)) return el('span', { className: 'muted', textContent: link.label });
    const size = sizeText(link.size);
    return el('a', { href: link.url, rel: 'noopener', textContent: size ? `${link.label} (${size})` : link.label });
  }

  /** What the top of the page offers: the visitor's own download, or a way on when there isn't one. */
  function heroFor(os, links) {
    if (os === 'ios' && !links.ios.some((l) => l.url)) {
      return {
        main: [{ label: 'Get Ferry for your computer', url: '#all' }],
        note: 'The iPhone and iPad app isn’t on the App Store yet. Get Ferry on your Mac or PC now, and pair your ' +
          'iPhone once the app is out.',
      };
    }
    if (PLATFORMS[os]) return { main: links[os], note: `${PLATFORMS[os].needs}.` };
    return {
      main: [{ label: 'Choose your system', url: '#all' }],
      note: os === 'chromeos'
        ? 'On a Chromebook, the Android app works where Google Play is turned on.'
        : 'We couldn’t tell which system you’re on.',
    };
  }

  /** Systems in the order the downloads list shows them: the visitor's own first. */
  function orderFor(os) {
    const all = ['mac', 'windows', 'linux', 'android', 'ios'];
    return PLATFORMS[os] ? [os].concat(all.filter((k) => k !== os)) : all;
  }

  function render(os, release, failed) {
    const links = linksFor(release);
    const version = versionOf(release);
    const hero = document.getElementById('get');
    const note = document.getElementById('getNote');
    hero.replaceChildren();

    const top = heroFor(os, links);
    // One clear button up top; a system's other files are in the downloads list.
    const main = top.main[0];
    hero.append(main.url && main.url.startsWith('#')
      ? el('a', { className: 'button primary', href: main.url, textContent: main.label })
      : buttonNode(main, 'button primary'));
    const direct = main.url && !main.url.startsWith('#');
    note.textContent = top.note + (version && direct ? ` Version ${version}.` : '');
    if (direct && !release && !failed) note.textContent += ' The first release isn’t out yet, so the links go to the releases page.';

    const list = document.getElementById('platforms');
    list.replaceChildren();
    for (const key of orderFor(os)) {
      const [first, ...rest] = links[key];
      const about = el('div', { className: 'about' }, [
        el('h3', {}, [PLATFORMS[key].name].concat(key === os ? [el('span', { className: 'tag', textContent: 'Your system' })] : [])),
        el('p', { className: 'muted', textContent: PLATFORMS[key].needs }),
      ]);
      const get = el('div', { className: 'get-one' });
      if (first.url && safeUrl(first.url)) {
        get.append(buttonNode(first, key === os ? 'button primary' : 'button'));
        if (rest.length) {
          const others = el('p', { className: 'others' }, ['Also: ']);
          rest.forEach((l, i) => {
            if (i) others.append(' · ');
            others.append(linkNode(l));
          });
          get.append(others);
        }
      } else {
        get.append(el('p', { className: 'soon', textContent: first.label }));
      }
      list.append(el('li', { className: `platform${key === os ? ' current' : ''}`, id: `p-${key}` }, [about, get]));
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

  const api = { detectOS, pickAssets, linksFor, heroFor, orderFor, versionOf, sizeText, safeUrl, RELEASES };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else {
    root.FerryDownload = api;
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
    else start();
  }
})(typeof window !== 'undefined' ? window : globalThis);
