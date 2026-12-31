"""Exercise the local Vite application with fake Tauri IPC. See docs/UI_TESTS.md."""

import argparse
import json
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

MOCK = r"""
window.auditCalls = [];
window.catalogFailure = false;
const profiles = ['A very long example modpack title for layout', 'Vanilla test'].map((name, i) => ({
  id: 'i' + i, name, mcVersion: '1.21.1', loader: 'fabric', loaderVersion: null,
  biome: 'plains', icon: null, iconPreset: null, wallpaper: null, ramMinMb: 1024,
  ramMaxMb: 4096, javaMajor: 21, javaPath: null, jvmArgs: '', width: 960, height: 540,
  fullscreen: false, playtimeSec: 0, playtimeDays: {}, lastPlayed: null, created: 1712340000,
}));
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener() {}};
window.__TAURI_INTERNALS__ = {
  metadata: {currentWindow: {label: 'main'}, currentWebview: {label: 'main'}},
  transformCallback: () => 1, unregisterCallback() {}, convertFileSrc: () => '/launcher.png',
  invoke: async (cmd, args) => {
    window.auditCalls.push([cmd, args]);
    switch (cmd) {
      case 'get_config': {
        const defaults = window.testDefaults ?? (await import('/src/store.ts')).DEFAULT_CONFIG;
        return {...defaults, activeAccount: 'a0', lang: window.testLanguage ?? 'en',
          checkLauncherUpdates: false, experimentalThemes: true};
      }
      case 'data_dir': return 'C:\\launcher-test';
      case 'list_instances': return profiles;
      case 'list_accounts': return ['Steve', 'Alex'].map((name, i) => ({id: 'a' + i, name, kind: 'offline'}));
      case 'get_system_ram_mb': return 16384;
      case 'list_mc_versions': return [{id: '1.21.1', kind: 'release'}];
      case 'account_skin': return null;
      case 'plugin_ui_slot': return {html: '', items: [], patch: {}};
      case 'plugin_ui_element': return {};
      case 'plugin:event|listen': return 1;
      case 'launcher_update_error': return null;
      case 'search_catalog':
        if (window.catalogFailure) throw new Error('Mock catalog offline');
        return {total: 24, hits: ['Sample package', 'Same name'].map((title, i) => ({
          id: 'p' + i, title, source: args.args.source, kind: args.args.kind,
          description: i ? 'Just a fixture' : 'Long token: ' + 'X'.repeat(90), author: 'Fixture',
          loaders: ['fabric'], categories: ['adventure'], versions: ['1.21.1'], downloads: 50,
          iconUrl: null, installed: false,
        }))};
      case 'catalog_project': return {body: 'Fake project ' + args.id, links: []};
      case 'delete_instance': case 'remove_account': case 'install_catalog_item':
        throw new Error('The UI smoke test must not trigger this operation');
      default: return [];
    }
  },
};
"""


def local_url(value):
    url = urlsplit(value)
    if url.scheme != 'http' or url.hostname not in ('127.0.0.1', 'localhost') or url.path not in ('', '/') or url.query:
        raise argparse.ArgumentTypeError('use a loopback HTTP origin such as http://127.0.0.1:1420')
    if url.username or url.password or url.fragment:
        raise argparse.ArgumentTypeError('do not pass credentials or fragments')
    return value.rstrip('/')


def open_app(browser, url, *, defaults=None, language='en'):
    page = browser.new_page(viewport={'width': 960, 'height': 600}, reduced_motion='reduce')
    page.set_default_timeout(10000)
    page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(url + '/') else route.abort())
    errors, requests = [], []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.on('request', lambda request: requests.append(request.url.rsplit('/', 1)[-1]))
    page.add_init_script(MOCK + f'\nwindow.testLanguage={json.dumps(language)};window.testDefaults={json.dumps(defaults)};')
    page.goto(url, wait_until='domcontentloaded')
    return page, errors, requests


def verify_dev(page):
    expect(page.locator('.pack-card').first).to_be_visible()
    page.evaluate('window.catalogFailure=true')
    page.get_by_role('button', name='CurseForge', exact=True).click()
    expect(page.get_by_text('Could not load popular modpacks.')).to_be_visible()
    expect(page.locator('.pack-card')).to_have_count(0)

    page.evaluate('window.catalogFailure=false')
    page.get_by_role('button', name='Try again').click()
    card = page.get_by_role('button', name='Same name', exact=True)
    card.focus()
    card.press('Enter')
    detail = page.get_by_role('dialog', name='Same name')
    expect(detail.get_by_text('Fake project p1')).to_be_visible()
    assert page.evaluate('window.auditCalls.some(([cmd,a])=>cmd==="catalog_project" && a.source==="curseforge" && a.id==="p1")')
    assert not page.evaluate('window.auditCalls.some(([cmd,a])=>cmd==="search_catalog"&&a.args.query==="Same name")')
    page.keyboard.press('Escape')
    expect(detail).to_have_count(0)
    expect(page.locator('#catalog-query')).to_be_focused()
    expect(page.locator('.lr').first).to_be_visible()

    page.evaluate('window.catalogFailure=true')
    page.get_by_role('button', name='Modrinth', exact=True).click()
    expect(page.locator('.lr')).to_have_count(0)
    error = page.get_by_text('Could not load the catalog.')
    expect(error).to_be_visible()
    page.wait_for_timeout(2250)  # Longer than the transient toast in the old UI.
    expect(error).to_be_visible()
    expect(page.locator('.lr')).to_have_count(0)
    page.evaluate('window.catalogFailure=false')
    page.get_by_role('button', name='Try again').click()
    expect(page.locator('.lr').first).to_be_visible()
    mods = page.get_by_role('button', name='Mods', exact=True)
    mods.press('Space')
    expect(mods).to_have_attribute('aria-pressed', 'true')
    description = page.locator('.cat-description').first
    expect(description).to_be_visible()
    assert description.evaluate('''element => {
      const range = document.createRange(); range.selectNodeContents(element);
      return range.getBoundingClientRect().right <= element.getBoundingClientRect().right + 1;
    }'''), 'Unbroken catalog text escaped its column'

    trigger = page.locator('#account-menu-trigger')
    trigger.press('Enter')
    expect(trigger).to_have_attribute('aria-expanded', 'true')
    expect(page.locator('#account-menu [aria-current="true"]')).to_be_focused()
    page.keyboard.press('Escape')
    expect(trigger).to_have_attribute('aria-expanded', 'false')
    expect(trigger).to_be_focused()
    trigger.click()
    sign_out = page.get_by_role('group', name='Accounts').get_by_role('button', name='Sign out')
    sign_out.click()
    confirm = page.get_by_role('alertdialog')
    expect(confirm.get_by_role('button', name='Cancel')).to_be_focused()
    assert page.evaluate('document.getElementById("body").inert')
    page.keyboard.press('Tab')
    expect(confirm.get_by_role('button', name='Sign out')).to_be_focused()
    page.keyboard.press('Tab')
    expect(confirm.get_by_role('button', name='Cancel')).to_be_focused()
    page.keyboard.press('Shift+Tab')
    expect(confirm.get_by_role('button', name='Sign out')).to_be_focused()
    page.keyboard.press('Escape')
    expect(confirm).to_have_count(0)
    assert not page.evaluate('document.getElementById("body").inert')
    expect(sign_out).to_be_focused()
    page.keyboard.press('Escape')

    page.locator('#sb').get_by_role('button', name='Settings', exact=True).click()
    scanner = page.get_by_role('switch', name='Mod scanner', exact=True)
    expect(scanner).to_have_attribute('aria-checked', 'false')
    scanner.press('Space')
    expect(scanner).to_have_attribute('aria-checked', 'true')
    measurements = page.evaluate('''async () => {
      const {useStore}=await import('/src/store.ts');
      const result=[];
      for (const [sidebar,fontScale] of [[190,.85],[320,1.3]]) {
        const state=useStore.getState();
        state.set({config:{...state.config,style:'custom',custom:{...state.config.custom,sidebar,fontScale}}});
        await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
        result.push([document.querySelector('#sb').offsetWidth,
          getComputedStyle(document.querySelector('.side-item')).fontSize,
          getComputedStyle(document.querySelector('.bottom-play')).fontSize]);
      }
      useStore.getState().toastMsg('Read this status');
      return result;
    }''')
    assert [values[0] for values in measurements] == [190, 320], measurements
    assert measurements[0][1] != measurements[1][1] and measurements[0][2] != measurements[1][2], measurements
    expect(page.get_by_role('status').filter(has_text='Read this status')).to_have_count(1)
    assert not page.evaluate('window.auditCalls.some(([cmd])=>["remove_account","install_catalog_item","delete_instance"].includes(cmd))')
    print('PASS: catalog and Home retry, exact project navigation, text wrapping, keyboard, dialog, theme, live region.')


def verify_production(browser, url, defaults):
    for language, home, heading, settings, animations in (
        ('ru', 'Главная', 'ПОПУЛЯРНЫЕ СБОРКИ', 'Настройки', 'Включить анимации'),
        ('en', 'Home', 'POPULAR MODPACKS', 'Settings', 'Enable animations'),
        ('de', 'Startseite', 'BELIEBTE MODPACKS', 'Einstellungen', 'Animationen aktivieren'),
        ('pl', 'Główna', 'POPULARNE MODPACKI', 'Ustawienia', 'Włącz animacje'),
    ):
        page, errors, requests = open_app(browser, url, defaults=defaults, language=language)
        expect(page.locator('#sb').get_by_role('button', name=home, exact=True)).to_be_visible()
        expect(page.get_by_text(heading, exact=True)).to_be_visible()
        initial = [asset for asset in requests if asset.endswith('.js')]
        bundled = language in ('ru', 'en')
        assert len(initial) == (1 if bundled else 2), initial
        assert not any(asset.startswith('AppSettings-') for asset in initial), initial
        if not bundled:
            assert any(asset.startswith(language + '-') for asset in initial), initial
        assert page.evaluate("""() => auditCalls.every(([cmd]) =>
            !['get_news', 'list_mc_versions', 'detect_javas', 'plugin_ui_slot', 'plugin_ui_element'].includes(cmd))""")
        page.locator('#sb').get_by_role('button', name=settings, exact=True).click()
        expect(page.get_by_role('switch', name=animations, exact=True)).to_be_visible()
        page.wait_for_function("auditCalls.some(([cmd]) => cmd === 'detect_javas')")
        assert any(asset.startswith('AppSettings-') for asset in requests)
        assert not errors, errors
        page.close()
        print(f'PASS: {language} production initial scripts={initial}; Settings loaded on demand.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--url', type=local_url, default='http://127.0.0.1:1420', help='Vite dev origin')
    parser.add_argument('--preview', type=local_url, help='optional Vite production preview origin')
    parser.add_argument('--chromium', help='path to an installed Chromium binary, if needed')
    options = parser.parse_args()
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=options.chromium)
        page, errors, _ = open_app(browser, options.url)
        verify_dev(page)
        assert not errors, errors
        if options.preview:
            defaults = page.evaluate('async () => (await import("/src/store.ts")).DEFAULT_CONFIG')
            verify_production(browser, options.preview, defaults)
        browser.close()


if __name__ == '__main__':
    main()
