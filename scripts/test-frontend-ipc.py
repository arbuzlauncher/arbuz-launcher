"""Offline behavior checks for the production frontend. Build first (pnpm build).
Requires Python Playwright and its Chromium, or FRONTEND_CHROMIUM for a local
browser. All Tauri calls and assets are served by mocks; no native actions run.
"""
import mimetypes
import os
from pathlib import Path
from urllib.parse import urlparse

from playwright.sync_api import sync_playwright

DIST = (Path(__file__).resolve().parents[1] / "dist").resolve()
URL = "http://arbuz.test/"
SETUP = r"""
window.calls = [];
window.count = (cmd) => calls.filter(([name]) => name === cmd).length;
window.h = {};
const callbacks = new Map(), events = new Map();
let next = 0;
window.fire = (name, payload) => {
  for (const id of events.get(name) || []) callbacks.get(id)?.({id, event:name, payload});
};
const profile = (id, name) => ({
  id, name, mcVersion:'1.21.5', loader:'vanilla', loaderVersion:null,
  biome:'plains', icon:null, iconPreset:null, wallpaper:null, ramMinMb:512,
  ramMaxMb:2048, javaMajor:21, javaPath:null, jvmArgs:'', width:900, height:600,
  fullscreen:false, playtimeSec:0, playtimeDays:{}, lastPlayed:null, created:1,
  scannerMode:null, pack:{source:'modrinth',projectId:id,versionId:'v1',versionName:'One'}
});
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener(){}};
window.__TAURI_INTERNALS__ = {
  metadata:{currentWindow:{label:'main'}, currentWebview:{windowLabel:'main',label:'main'}},
  transformCallback:(cb) => {const id=++next;callbacks.set(id,cb);return id;},
  unregisterCallback:(id) => callbacks.delete(id), convertFileSrc:()=>'',
  invoke:async (cmd,args) => {
    calls.push([cmd,args]);
    if (window.h[cmd]) return h[cmd](args);
    switch (cmd) {
      case 'plugin:event|listen':
        events.set(args.event, [...events.get(args.event) || [], args.handler]);
        return args.handler;
      case 'get_config': return {
        lang:'ru',dark:true,accent:'#5fb339',style:'flat',onboarded:true,anim:{},custom:{},
        pluginSettings:{},moves:{},serversUrl:'',aiProvider:'opencode',aiApiKey:'',aiBaseUrl:'',
        aiModel:'',aiPackModel:'',aiPackSource:'',themePack:'',curseforgeApiKey:'',
        proxyHost:'',proxyUser:'',proxyPass:'',
        checkLauncherUpdates:location.search==='?launcher-update'
      };
      case 'list_instances': return [profile('a','Profile A'),profile('b','Profile B')];
      case 'data_dir': return '/mock';
      case 'get_system_ram_mb': return 16384;
      case 'plugin_ui_slot': return {items:[]};
      case 'plugin_ui_element': return {};
      case 'search_catalog': return {hits:[],total:0};
      case 'check_updates': return [{name:'Update '+args.id,file:args.id+'.jar',newVersion:'2.0'}];
      case 'apply_updates': return 0;
      case 'ms_begin': return {
        verification_uri:'https://example.invalid/',
        user_code:'TEST-'+count(cmd), interval:1
      };
      case 'pack_info': return {
        id:args.id,name:'Info '+args.id,manifest:{name:'Manifest '+args.id,description:'',author:'',
        summary:'',version:'1.0',icon:null}, mcVersion:'1.21.5',loader:'vanilla',loaderVersion:null,
        mods:0,modsTotal:0,configs:1,sizeBytes:128,icon:null
      };
      case 'pack_configs': return [{path:'config/sample.json',size:10,kind:'json',modId:null,modName:null}];
      case 'read_pack_config': return new Promise(resolve => {
        (window.completeRead ||= {})[args.id] = () => resolve({
          path:args.path,content:JSON.stringify({from:args.id}),size:12,hasBackup:false
        });
      });
      case 'validate_pack_config': return {ok:true,message:'ok'};
      case 'save_pack_config': return {path:args.path,content:args.content,size:15,hasBackup:true};
      default: return [];
    }
  }
};
"""


def local_assets(route):
    url = urlparse(route.request.url)
    if url.hostname != "arbuz.test":
        route.abort()
        return
    path = (DIST / (url.path.lstrip("/") or "index.html")).resolve()
    if not path.is_relative_to(DIST) or not path.is_file():
        route.fulfill(status=404, body="")
        return
    route.fulfill(
        status=200, content_type=mimetypes.guess_type(path)[0] or "application/octet-stream",
        body=path.read_bytes(),
    )


def profile(page):
    page.get_by_role("button", name="Установки", exact=True).click()
    page.locator(".inst-main", has_text="Profile A").click()


def tab(page, name):
    page.locator(".sd", has_text=name).click()


def switch_b(page):
    page.locator(".bottom-cur").click()
    page.locator(".bottom-pick").get_by_text("Profile B", exact=True).click()


def test_auth(page):
    page.evaluate("""() => {
      h.ms_poll = ({attempt}) => count('ms_poll') === 1
        ? Promise.reject('Mock timeout')
        : new Promise(resolve => { (window.completeLogin ||= {})[attempt] = resolve; });
    }""")
    page.get_by_role("button", name="Аккаунты", exact=True).click()
    add = page.get_by_role("button", name="+ Microsoft", exact=True)
    add.click()
    page.get_by_text("Mock timeout", exact=True).wait_for()
    page.get_by_role("button", name="Попробовать снова", exact=True).click()
    page.get_by_text("TEST-2", exact=True).wait_for()
    page.wait_for_function("count('ms_poll')===2")
    old_id = page.evaluate("calls.filter(c=>c[0]==='ms_poll')[1][1].attempt")
    page.get_by_role("button", name="Открыть браузер", exact=True).click()
    page.locator(".mod").get_by_role("button", name="Закрыть", exact=True).click()
    page.wait_for_function("count('ms_cancel')>=2")
    add.click()
    page.get_by_text("TEST-3", exact=True).wait_for()
    page.wait_for_function("count('ms_poll')===3")
    assert old_id != page.evaluate("calls.filter(c=>c[0]==='ms_poll')[2][1].attempt")
    assert page.evaluate("(old)=>calls.some(([cmd,p])=>cmd==='ms_cancel'&&p.attempt===old)", old_id)
    page.evaluate("(old)=>{completeLogin[old]({id:'obsolete'});}", old_id)
    page.get_by_text("TEST-3", exact=True).wait_for()
    assert page.get_by_role("dialog").is_visible()



def test_update_scope(page):
    profile(page)
    page.locator('button[title="Контент"]').click()
    assert page.locator(".sd.on").inner_text() == "Контент"
    tab(page, "Обновления")
    button = page.get_by_role("button", name="Обновить моды", exact=True)
    button.click()
    apply = page.get_by_role("button", name="Обновить выбранные (1)", exact=True)
    apply.wait_for()
    switch_b(page)
    assert not apply.is_visible()
    page.evaluate("() => {h.check_updates=()=>{throw 'Mock network failure'};}")
    button.click()
    page.get_by_role("alert", name="").filter(has_text="Mock network failure").wait_for()
    assert not page.get_by_text("Обновлений нет — всё уже свежее.", exact=True).is_visible()
    page.evaluate("() => {delete h.check_updates;}")
    button.click()
    apply.click()
    call = page.evaluate("calls.find(c=>c[0]==='apply_updates')[1]")
    assert call == {"id": "b", "files": ["b.jar"]}, call


def test_config_scope(page):
    profile(page)
    tab(page, "Сборка")
    page.locator(".pk-cfg-item").click()
    page.wait_for_function("!!window.completeRead?.a")
    switch_b(page)
    page.get_by_text("Manifest b", exact=True).wait_for()
    page.evaluate("completeRead.a()")
    assert not page.locator(".pk-editor textarea").is_visible()
    page.locator(".pk-cfg-item").click()
    page.wait_for_function("!!window.completeRead.b")
    page.evaluate("completeRead.b()")
    control = page.locator(".pk-editor textarea")
    control.wait_for()
    assert control.input_value() == '{"from":"b"}'


def change_name(page):
    profile(page)
    page.locator('input[value="Profile A"]').fill("Changed")


def test_close_flush(page):
    page.evaluate("() => {h.update_instance=()=>new Promise(r=>window.finishSave=r);}")
    change_name(page)
    page.get_by_role("button", name="Close", exact=True).evaluate("(b)=>b.click()")
    page.wait_for_function("count('update_instance')===1 && !!window.finishSave")
    assert page.evaluate("count('plugin:window|close')") == 0
    assert page.evaluate("calls.find(c=>c[0]==='update_instance')[1]") == {
        "id": "a", "patch": {"name": "Changed"}
    }
    page.evaluate("finishSave()")
    page.wait_for_function("count('plugin:window|close')===1")


def test_native_exit_flush(page):
    page.evaluate("() => {h.update_instance=()=>new Promise(r=>window.finishSave=r);}")
    change_name(page)
    page.wait_for_function("count('launcher_exit_flush_ready')===1")
    page.evaluate("fire('launcher-before-exit',43)")
    page.wait_for_function("!!window.finishSave")
    assert page.evaluate("count('launcher_exit_flush_result')") == 0
    page.evaluate("finishSave()")
    page.wait_for_function("count('launcher_exit_flush_result')===1")
    assert page.evaluate("calls.find(c=>c[0]==='launcher_exit_flush_result')[1]") == {
        "ticket": 43, "saved": True,
    }


def test_launcher_update_waits_for_settings(page):
    page.goto(URL + "?launcher-update")
    page.evaluate("""() => {
      h.check_launcher_update=()=>new Promise(r=>window.showUpdate=r);
      h.launcher_update_download=()=>'/mock/installer';
      h.update_instance=()=>new Promise(r=>window.finishSave=r);
    }""")
    change_name(page)
    page.wait_for_function("!!window.showUpdate && !!window.finishSave")
    page.evaluate("""() => showUpdate({
      version:'1.0.11',current:'1.0.10',page:'',download:'https://example.invalid/',
      notes:'',autoInstall:true
    })""")
    dialog = page.get_by_role("dialog", name="Обновление лаунчера")
    dialog.get_by_role("button", name="Обновить и перезапустить").click()
    page.wait_for_function("count('launcher_update_download')===1")
    assert page.evaluate("count('launcher_update_install')") == 0
    page.evaluate("finishSave()")
    page.wait_for_function("count('launcher_update_install')===1")


def test_stop_before_dispatch(page):
    page.evaluate("() => {h.update_instance=()=>new Promise(r=>window.finishSave=r);}")
    change_name(page)
    page.locator(".bottom-play").click()
    page.locator(".bottom-play.run").click()
    page.wait_for_function("!!window.finishSave")
    page.evaluate("finishSave()")
    page.locator(".bottom-play:not(.run)").wait_for()
    assert page.evaluate("count('launch_instance')") == 0
    assert page.evaluate("count('stop_instance')") == 0


def test_stop_after_dispatch(page):
    page.evaluate("() => {h.launch_instance=()=>new Promise(r=>window.finishLaunch=r);}")
    page.locator(".bottom-play").click()
    page.wait_for_function("!!window.finishLaunch")
    page.locator(".bottom-play.run").click()
    assert page.evaluate("count('stop_instance')") == 0
    page.evaluate("fire('launch-ready',{id:'a'})")
    page.wait_for_function("count('stop_instance')===1")
    page.evaluate("finishLaunch()")


def test_failed_settings_blocks_play(page):
    page.locator(".side-item", has_text="Настройки").click()
    toggle = page.locator(".sw", has_text="Включить анимации").locator(".tg")
    page.evaluate("() => {h.set_config=()=>{throw 'Mock save failed'};}")
    toggle.click()
    page.get_by_role("alert").filter(has_text="Mock save failed").wait_for()
    page.locator(".bottom-play").click()
    page.wait_for_function("count('set_config')===2")
    page.locator(".bottom-play:not(.run)").wait_for()
    assert page.evaluate("count('launch_instance')") == 0


def test_benchmark_failed_launch_clears_lease(page):
    profile(page)
    tab(page, "Бенчмарк")
    page.evaluate("() => {h.launch_instance=()=>{throw 'Choose an account'};}")
    button = page.get_by_role("button", name="Запустить бенчмарк", exact=True)
    button.click()
    page.wait_for_function("count('benchmark_cancel')===1")
    assert page.evaluate("calls.find(c=>c[0]==='benchmark_cancel')[1].id") == "a"
    button.click()
    page.wait_for_function("count('benchmark_start')===2")


def main():
    if not (DIST / "index.html").is_file():
        raise SystemExit("Run pnpm build first")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            executable_path=os.environ.get("FRONTEND_CHROMIUM"), args=["--no-sandbox"],
        )
        for test in (
            test_auth, test_update_scope, test_config_scope, test_close_flush, test_native_exit_flush, test_launcher_update_waits_for_settings,
            test_stop_before_dispatch, test_stop_after_dispatch,
            test_failed_settings_blocks_play, test_benchmark_failed_launch_clears_lease,
        ):
            page = browser.new_page(viewport={"width": 1450, "height": 1000}, reduced_motion="reduce")
            page.set_default_timeout(8_000)
            page.route("**/*", local_assets)
            page.add_init_script(SETUP)
            page.goto(URL)
            try:
                test(page)
                print(f"PASS {test.__name__}", flush=True)
            finally:
                page.close()
        browser.close()


if __name__ == "__main__":
    main()
