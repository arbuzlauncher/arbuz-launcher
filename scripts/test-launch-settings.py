#!/usr/bin/env python3
"""Chromium regression through the real profile/global settings components; Tauri IPC is mocked."""
import argparse
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

harness = runpy.run_path(str(Path(__file__).with_name('test-ui-smoke.py')))
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--url', type=harness['local_url'], default='http://127.0.0.1:1420')
parser.add_argument('--chromium')
args = parser.parse_args()
with sync_playwright() as pw:
    browser = pw.chromium.launch(executable_path=args.chromium)
    page, errors, _ = harness['open_app'](browser, args.url)
    expect(page.locator('.pack-card').first).to_be_visible()
    page.evaluate("""async () => {
      const t=window.__TAURI_INTERNALS__, prior=t.invoke;
      t.invoke=async (cmd,args) => {
        if(cmd==='list_loader_versions'){
          if(args.loader==='forge') return new Promise(resolve=>window.completeForge=resolve);
          return ['0.16.14'];
        }
        return prior(cmd,args);
      };
      const {useStore}=await import('/src/store.ts');
      useStore.getState().set({sel:'i0',view:'p',sec:'g'});
    }""")
    loader = page.locator('label').filter(has_text='Loader version').locator('xpath=following-sibling::select[1]')
    expect(loader.locator('option[value="0.16.14"]')).to_have_count(1)
    page.get_by_role('button', name='Forge', exact=True).click()
    expect(loader).to_be_disabled()
    expect(loader.locator('option[value="0.16.14"]')).to_have_count(0)
    page.wait_for_function('Boolean(window.completeForge)')
    page.evaluate('window.completeForge(["1.21.1-52.0.8"])')
    expect(loader).to_be_enabled()
    loader.select_option('1.21.1-52.0.8')
    page.wait_for_function("""window.auditCalls.some(([cmd,a])=>cmd==='update_instance'&&a.id==='i0'&&
      a.patch.loaderVersion==='1.21.1-52.0.8')""")
    assert not page.evaluate("""window.auditCalls.some(([cmd,a])=>cmd==='update_instance'&&
      a.patch.loader==='forge'&&a.patch.loaderVersion==='0.16.14')""")
    print('PASS: stale Fabric entries are not selectable/saved while Forge data is pending; supported pin saves.')
    page.evaluate("""() => {
      const t=window.__TAURI_INTERNALS__, prior=t.invoke;
      t.invoke=async (cmd,args) => {
        const reply=await prior(cmd,args);
        return cmd==='detect_javas'
          ? ['/fixture/a/bin/java','/fixture/b/bin/java'].map(path=>({path,major:21,version:'21.0.1'}))
          : reply;
      };
    }""")
    page.locator('#sb').get_by_role('button',name='Settings',exact=True).click()
    choices=page.get_by_role('radio').filter(has_text='Java 21')
    expect(choices).to_have_count(2)
    choices.nth(1).press('Space')
    expect(choices.nth(1)).to_have_attribute('aria-checked','true')
    expect(choices.nth(0)).to_have_attribute('aria-checked','false')
    page.wait_for_function("""window.auditCalls.some(([cmd,a])=>cmd==='set_config'&&
      a.cfg.defaultJavaPath==='/fixture/b/bin/java'&&a.cfg.defaultJava===21)""")
    print('PASS: same-major JVM choices have independent state; selected executable path is sent to IPC.')
    assert not errors, errors
    browser.close()
