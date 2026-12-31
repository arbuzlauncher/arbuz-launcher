"""Drive the real updater dialog using the ordinary local-only UI smoke fixture."""
import argparse
from pathlib import Path
import runpy

from playwright.sync_api import expect, sync_playwright


smoke = runpy.run_path(str(Path(__file__).with_name('test-ui-smoke.py')))
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--url', type=smoke['local_url'], default='http://127.0.0.1:1420')
parser.add_argument('--chromium')
options = parser.parse_args()
with sync_playwright() as pw:
    browser = pw.chromium.launch(executable_path=options.chromium)
    page = browser.new_page(viewport={'width': 960, 'height': 600}, reduced_motion='reduce')
    page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(options.url + '/') else route.abort())
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.add_init_script(smoke['MOCK'] + """
        window.testLanguage = 'ru';
        const mockInvoke = window.__TAURI_INTERNALS__.invoke;
        window.__TAURI_INTERNALS__.invoke = async (command, args) => {
          if (command === 'get_config') {
            await new Promise(resolve => { window.completeSettingsRead = resolve; });
          }
          if (command === 'launcher_update_error') return 'Previous launch failed (offline test). ' + 'path/'.repeat(180);
          if (command === 'launcher_update_download') {
            window.auditCalls.push([command,args]);
            if (!window.updateDownloadRetried) {
              window.updateDownloadRetried = true;
              throw new Error('Offline test download failed');
            }
            return '/test/verified.AppImage';
          }
          return mockInvoke(command, args);
        };
    """)
    page.goto(options.url, wait_until='domcontentloaded')
    page.wait_for_function("typeof completeSettingsRead === 'function'")
    assert not page.evaluate("window.auditCalls.some(([cmd]) => cmd === 'launcher_update_ui_ready')")
    page.evaluate("completeSettingsRead()")
    page.wait_for_function("window.auditCalls.some(([cmd]) => cmd === 'launcher_update_ui_ready')")
    error = page.get_by_role('dialog', name='Не удалось установить обновление')
    expect(error.get_by_text('Previous launch failed (offline test).')).to_be_visible()
    error.get_by_role('button', name='Скачать вручную').click()
    assert page.evaluate("window.auditCalls.some(([cmd,a]) => cmd === 'plugin:opener|open_url' && a.url === 'https://github.com/arbuzlauncher/arbuz-launcher/releases')")
    close = error.get_by_role('button', name='Закрыть')
    assert close.evaluate("el => el.getBoundingClientRect().right <= el.closest('[role=dialog]').getBoundingClientRect().right")
    page.evaluate("""async () => {
      const {useStore} = await import('/src/store.ts');
      window.state = useStore.getState;
      state().set({appUpdate: {version:'1.0.12',current:'1.0.11',notes:'',page:'',download:'https://example.invalid',
        autoInstall:false, manualInstallReason:'readOnly'}});
    }""")
    update = page.get_by_role('dialog', name='Обновление лаунчера')
    close.click()
    expect(error).to_have_count(0)
    assert page.evaluate("window.auditCalls.some(([cmd]) => cmd === 'launcher_update_dismiss_error')")
    expect(update.get_by_role('button', name='Закрыть')).to_be_focused()
    action = update.get_by_role('button', name='Обновить и перезапустить')
    expect(update.get_by_text('Для замены AppImage нет доступа к папке. Обновите файл вручную.')).to_be_visible()
    expect(action).to_have_count(0)
    page.evaluate("""state().set({appUpdate:{...state().appUpdate, page:'https://example.invalid/info',
                  download:'', manualInstallReason:'noAsset'}})""")
    expect(update.get_by_text('В этом релизе нет файла для вашей установки.')).to_be_visible()
    expect(update.get_by_role('button', name='Скачать вручную')).to_have_count(0)
    expect(update.get_by_role('button', name='Что нового')).to_be_visible()
    page.evaluate("state().set({appUpdate:{...state().appUpdate, download:'https://example.invalid/file'}})")
    page.wait_for_function("state().instances.some(i => i.id === 'i0')")
    page.evaluate("state().set({appUpdate:{...state().appUpdate, autoInstall:true,manualInstallReason:null}, running:{i0:0}})")
    expect(action).to_be_disabled()
    expect(update.get_by_text('Закройте Minecraft перед обновлением лаунчера.')).to_be_visible()
    assert not page.evaluate("window.auditCalls.some(([cmd]) => cmd === 'launcher_update_install')")
    page.evaluate("state().set({running:{'launcher-update':75}, live:{}})")
    expect(action).to_be_enabled()
    action.click()
    expect(update.get_by_role('alert')).to_contain_text('Offline test download failed')
    expect(action).to_be_enabled()
    action.click()
    page.wait_for_function("window.auditCalls.some(([cmd,a]) => cmd === 'launcher_update_install' && a.path === '/test/verified.AppImage')")
    expect(update.get_by_role('alert')).to_have_count(0)
    assert not errors, errors
    browser.close()
    print('PASS: update error layout and focus, manual links, game guard, download failure and retry.')
