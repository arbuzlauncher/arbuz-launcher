"""Offline behavior checks for the production frontend. Build first (pnpm build).
Requires Python Playwright and its Chromium, or FRONTEND_CHROMIUM for a local
browser. All Tauri calls and assets are served by mocks; no native actions run.
"""
import mimetypes
import os
from pathlib import Path
from urllib.parse import urlparse

from playwright.sync_api import expect, sync_playwright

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
    if (window.h[cmd]) {
      const reply = await h[cmd](args);
      return ['read_pack_config','save_pack_config','restore_pack_config'].includes(cmd) && reply && !reply.binding
        ? {...reply, binding:{gameDir:null,gameDirBinding:null}} : reply;
    }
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
      case 'list_mc_versions': return location.search === '?custom-version'
        ? [{id:'local~fixture',kind:'custom',releaseTime:''},{id:'1.20.1',kind:'release',releaseTime:''}] : [];
      case 'list_loader_versions': return location.search === '?custom-version' && args.mcVersion === '1.20.1'
        ? ['1.20.1-47.1.106'] : [];
      case 'data_dir': return '/mock';
      case 'launcher_update_error': return location.search === '?launcher-update-error'
        ? 'Fixture: cannot install update' : null;
      case 'get_system_ram_mb': return 16384;
      case 'plugin_ui_slot': return {items:[]};
      case 'plugin_ui_element': return {};
      case 'search_catalog': return {hits:[],total:0};
      case 'check_updates': {
        const file=args.id+'.jar';
        return [{name:'Update '+args.id,file,newVersion:'2.0',choice:{file,source:'modrinth',
          projectId:args.id,currentVersionId:'old',currentSha1:'digest',versionId:'v2'}}];
      }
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
          path:args.path,content:JSON.stringify({from:args.id}),size:12,hasBackup:false,binding:{gameDir:null,gameDirBinding:null}
        });
      });
      case 'validate_pack_config': return {ok:true,message:'ok'};
      case 'save_pack_config': return {path:args.path,content:args.content,size:15,hasBackup:true,binding:{gameDir:null,gameDirBinding:null}};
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


def test_custom_versions_and_first_neoforge_line(page):
    page.goto(URL + '?custom-version')
    profile(page)
    picker = page.locator('select').filter(has=page.locator('option[value="local~fixture"]'))
    picker.select_option('1.20.1')
    page.get_by_role('button', name='NeoForge', exact=True).click()
    page.get_by_role('option', name='Автоматически (1.20.1-47.1.106)', exact=True).wait_for(state='attached')
    page.evaluate("() => {h.update_instance=({patch})=>patch.name ? new Promise(r=>window.finishVersionForm=r) : undefined;}")
    page.locator('label.l', has_text='Название').locator('xpath=following-sibling::input[1]').fill('Edited fixture')
    page.get_by_role('button', name='Своя версия', exact=True).click()
    manager = page.get_by_role('dialog', name='Своя версия')
    remove = manager.locator('.sw', has_text='local~fixture').get_by_role('button', name='Удалить')
    remove.click()
    alert = page.get_by_role('alertdialog')
    assert 'local~fixture' in alert.inner_text()
    alert.get_by_role('button', name='Отмена', exact=True).click()
    assert page.evaluate("count('remove_custom_version')") == 0
    remove.click()
    alert.get_by_role('button', name='Удалить', exact=True).click()
    page.wait_for_function("Boolean(window.finishVersionForm)")
    assert page.evaluate("count('remove_custom_version')") == 0
    page.evaluate('window.finishVersionForm()')
    page.wait_for_function("count('remove_custom_version') === 1")
    manager.locator('.sw', has_text='local~fixture').wait_for(state='detached')
    # The store repaint and the modal's pending state clear independently.
    expect(manager.get_by_role('button', name='Отмена', exact=True)).to_be_enabled()
    page.keyboard.press('Escape')
    manager.wait_for(state='detached')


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
    assert call == {"id": "b", "files": ["b.jar"], "selected": [{"file":"b.jar",
        "source":"modrinth","projectId":"b","currentVersionId":"old","currentSha1":"digest","versionId":"v2"}]}, call


def test_partial_catalog_updates(page):
    profile(page)
    tab(page, "Обновления")
    page.evaluate("""() => {h.check_updates=({detailed})=>{if(!detailed) throw 'missing detailed request';
      const file='resourcepacks/healthy.zip';
      return {updates:[{file,name:'Healthy',newVersion:'2',choice:{file,source:'curseforge',
        projectId:'777',currentVersionId:'1000',currentSha1:'digest',versionId:'2000'}}],
        errors:['CurseForge 779: 503']};}}""")
    page.get_by_role("button", name="Обновить моды", exact=True).click()
    page.get_by_role("alert").filter(has_text="CurseForge 779: 503").wait_for()
    assert not page.get_by_text("Обновлений нет — всё уже свежее.", exact=True).is_visible()
    page.get_by_role("button", name="Обновить выбранные (1)", exact=True).click()
    page.wait_for_function("count('apply_updates')===1")
    assert page.evaluate("calls.find(c=>c[0]==='apply_updates')[1]") == {
        "id":"a","files":["resourcepacks/healthy.zip"],"selected":[{"file":"resourcepacks/healthy.zip",
        "source":"curseforge","projectId":"777","currentVersionId":"1000","currentSha1":"digest","versionId":"2000"}]}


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


def test_previous_update_error_is_dismissible(page):
    page.goto(URL + "?launcher-update-error")
    dialog = page.get_by_role("dialog", name="Не удалось установить обновление")
    dialog.get_by_text("Fixture: cannot install update", exact=True).wait_for()
    dialog.get_by_role("button", name="Закрыть", exact=True).click()
    dialog.wait_for(state="hidden")
    assert page.evaluate("count('launcher_update_dismiss_error')") == 1
    assert page.evaluate("count('launcher_update_install')") == 0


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


def test_benchmark_rechecks_profile_edits_made_after_reservation_starts(page):
    for fail in (False, True):
        # Reload case fixtures to isolate the store and persistence leases.
        page.goto(URL)
        page.evaluate(
            """fail => {
              window.savedJvm=''; window.played=[];
              h.benchmark_start=()=>new Promise(r=>window.finishBench=()=>r());
              h.benchmark_cancel=()=>{};
              h.update_instance=({id,patch})=>new Promise((resolve,reject)=>{
                if(id!=='a') throw Error('Wrong fixture profile');
                window.finishJvm=()=>fail ? reject('Fixture cannot save JVM arguments') :
                  (window.savedJvm=patch.jvmArgs, resolve());
              });
              h.launch_instance=()=>{played.push(window.savedJvm);};
            }""", fail)
        profile(page)
        tab(page, "Бенчмарк")
        page.get_by_role("button", name="Запустить бенчмарк", exact=True).click()
        page.wait_for_function("typeof finishBench==='function'")
        tab(page, "Java и память")
        page.get_by_placeholder("-Xss1M -XX:+UseG1GC", exact=True).fill("-Dfixture.mode=new")
        page.wait_for_function("typeof finishJvm==='function'")
        page.evaluate("finishBench()")
        page.evaluate("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))")
        assert page.evaluate("count('launch_instance')===0")
        page.evaluate("finishJvm()")
        page.wait_for_function("count('benchmark_cancel')===1")
        if fail:
            assert page.evaluate("count('launch_instance')===0")
            page.locator(".toast").filter(has_text="Fixture cannot save JVM arguments").wait_for()
        else:
            assert page.evaluate("played") == ["-Dfixture.mode=new"]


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


def test_scanner_keeps_findings_when_quarantine_fails(page):
    page.evaluate("""() => {
      h.scanner_quarantine=()=>Promise.reject('Fixture quarantine error');
      h.scan_mods=()=>[{
        file:'mods/example.jar',name:'Example fixture',sha256:'a'.repeat(64),
        score:100,level:'danger',findings:[{rule:'R6',code:'r6_limits',
          weight:100,place:'archive',what:'Fixture scan limit',hard:false}],
        knownHash:false,offlineLookup:false,incomplete:true,unverified:true,allowed:false
      }];
    }""")
    profile(page)
    tab(page, "Безопасность")
    page.get_by_role("alert").filter(has_text="Fixture quarantine error").wait_for()
    row = page.get_by_role("button", name="Example fixture", exact=False)
    row.wait_for()
    assert "не проверено: 1" in page.locator(".panel", has=row).last.inner_text()
    assert "опасных: 0" in page.locator(".panel", has=row).last.inner_text()
    row.focus()
    row.press("Enter")
    assert row.get_attribute("aria-expanded") == "true"
    page.get_by_text("Fixture scan limit", exact=True).wait_for()


def test_scanner_keeps_quarantine_when_scan_fails(page):
    page.evaluate("""() => {
      h.scan_mods=()=>Promise.reject('Fixture scan error');
      h.scanner_quarantine=()=>['held-example.jar'];
    }""")
    profile(page)
    tab(page, "Безопасность")
    page.get_by_role("alert").filter(has_text="Fixture scan error").wait_for()
    page.get_by_text("held-example.jar", exact=True).wait_for()
    assert not page.get_by_text("В папках профиля нет архивов для проверки.", exact=True).is_visible()


def test_scanner_separates_origin_from_detection(page):
    page.evaluate("""() => {
      h.scan_mods=()=>[{
        file:'mods/local.jar',name:'Local fixture',sha256:'b'.repeat(64),
        score:5,level:'suspicious',findings:[],
        knownHash:false,offlineLookup:true,incomplete:false,unverified:false,
        originReviewOnly:true,allowed:false
      }];
    }""")
    profile(page)
    tab(page, "Безопасность")
    page.get_by_text("подозрительных: 0", exact=True).wait_for()
    page.get_by_text("проверить происхождение: 1", exact=True).wait_for()
    page.get_by_text("Происхождение файла требует подтверждения", exact=False).wait_for()



def catalog_fixture(page):
    page.evaluate("""() => {
      h.search_catalog=({args})=>({total:2,hits:['one','two'].map(id=>({
        id,title:'Fixture '+id,source:'modrinth',kind:args.kind,description:'Fixture',author:'QA',
        loaders:[],categories:[],versions:['1.21.5'],downloads:0,iconUrl:null,installed:false
      }))});
    }""")
    page.get_by_role("button", name="Каталог", exact=True).click()


def test_datapack_picker_keeps_profile_and_per_world_ownership(page):
    catalog_fixture(page)
    page.evaluate("""() => {
      h.list_worlds=({id})=>id==='a'?new Promise(r=>window.finishOldWorld=()=>r([{dir:'old',name:'Old world'}]))
        :[{dir:'Here',name:'World with pack'},{dir:'There',name:'World without pack'}];
      h.installed_datapack_worlds=({id,source,projectId})=>
        id==='b' && source==='modrinth' && projectId==='one'?['Here']:[];
    }""")
    page.locator('[data-k="btab-dp"]').click()
    install=page.get_by_role("button",name="Установить",exact=True).first
    install.click()
    page.locator(".acc-card",has_text="Profile A").click()
    page.wait_for_function("typeof finishOldWorld==='function'")
    page.get_by_label("Установить в").select_option("b")
    page.evaluate("finishOldWorld()")
    assert not page.get_by_text("Old world",exact=True).is_visible()
    install.click()
    page.locator(".acc-card",has_text="Profile B").click()
    dialog=page.locator(".mod",has_text="Выберите мир")
    dialog.get_by_text("Установлено",exact=True).wait_for()
    assert page.evaluate("!count('list_content') && count('installed_datapack_worlds')===2")
    dialog.get_by_text("World without pack",exact=True).click()
    page.wait_for_function("count('install_catalog_item')===1")
    assert page.evaluate("""calls.some(([n,a])=>n==='install_catalog_item' && a.instanceId==='b' &&
        a.world==='There' && a.projectId==='one')""")


def test_late_pack_versions_never_replace_current_project(page):
    catalog_fixture(page)
    page.evaluate("""() => {
      h.list_modpack_versions=({projectId})=>new Promise(r=>(window.packVersions ||= {})[projectId]=()=>r([
            {id:projectId+'-v1',name:'Release '+projectId,mcVersion:'1.21.5',loader:'fabric',date:''}]));
    }""")
    page.locator('[data-k="btab-pk"]').click()
    create=page.locator(".lr").get_by_role("button",name="Создать профиль",exact=True)
    create.first.click()
    page.wait_for_function("typeof window.packVersions?.one==='function'")
    # Backdrop dismissal is user-visible even while the HTTP request is pending.
    page.locator(".ov").last.click(position={"x":2,"y":2})
    create.nth(1).click()
    page.wait_for_function("typeof window.packVersions?.two==='function'")
    page.evaluate("packVersions.two()")
    page.get_by_text("Release two",exact=True).wait_for()
    page.evaluate("packVersions.one()")
    assert not page.get_by_text("Release one",exact=True).is_visible()
    assert page.get_by_text("Release two",exact=True).is_visible()



def test_launcher_update_latest_result_and_changed_offer(page):
    page.add_init_script("""
      window.updateReplies=[];
      window.offer=version=>({version,current:'1.0.11',notes:'',page:'',
        download:'https://example.invalid/'+version,autoInstall:true});
      h.check_launcher_update=()=>new Promise(resolve=>updateReplies.push(version=>resolve(version?offer(version):null)));
      h.launcher_update_download=()=>null;
    """)
    page.goto(URL + '?launcher-update')
    page.get_by_role('button',name='Настройки',exact=True).first.click()
    check = page.get_by_role('button',name='Проверить обновления лаунчера',exact=True)
    update = page.get_by_role('dialog',name='Обновление лаунчера')
    page.wait_for_function('updateReplies.length===1')
    check.click(); check.click()
    page.wait_for_function('updateReplies.length===3')
    page.evaluate("updateReplies[2]('1.0.13')")
    update.get_by_text('Доступна версия 1.0.13, у вас 1.0.11.').wait_for()
    page.evaluate("updateReplies[1](null); updateReplies[0]('1.0.12')")
    page.evaluate("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))")
    assert update.get_by_text('Доступна версия 1.0.13, у вас 1.0.11.').is_visible()
    update.get_by_role('button',name='Обновить и перезапустить').click()
    page.wait_for_function("count('launcher_update_download')===1 && updateReplies.length===4")
    assert page.evaluate("""calls.some(([cmd,a])=>cmd==='launcher_update_download'
        && a.expectedVersion==='1.0.13' && a.expectedDownload==='https://example.invalid/1.0.13')""")
    update.wait_for(state='detached')
    page.evaluate("updateReplies[3]('1.0.14')")
    update.get_by_text('Доступна версия 1.0.14, у вас 1.0.11.').wait_for()
    assert update.get_by_role('button',name='Обновить и перезапустить').is_enabled()
    assert page.evaluate("count('launcher_update_install')") == 0

def test_relocated_data_surfaces_retry_and_loads_after_reconnect(page):
    page.add_init_script("""
      window.dataConnected=false;
      const baseInvoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async (cmd,args)=>{
        if (!dataConnected && ['get_config','list_instances'].includes(cmd)) {
          calls.push([cmd,args]);
          throw 'Недоступна выбранная папка данных Arbuz: D:/preserved-data';
        }
        return baseInvoke(cmd,args);
      };
    """)
    page.goto(URL)
    page.get_by_role('alert').filter(has_text='D:/preserved-data').wait_for()
    assert page.locator('#sb').count() == 0
    assert page.evaluate("!count('list_mc_versions') && !count('list_accounts') && !count('set_config')")
    page.evaluate("window.dataConnected=true")
    page.get_by_role('main').get_by_role('button').click()
    profile(page)
    page.wait_for_function("count('get_config')===2 && count('list_instances')>=2 && count('list_mc_versions')===1")
    page.locator('.screen-title').filter(has_text='Profile A').wait_for()


def test_legacy_migration_retry_lists_profiles_after_publication(page):
    page.add_init_script("""
      const baseInvoke=window.__TAURI_INTERNALS__.invoke;
      let configReads = 0, migrated = false;
      window.__TAURI_INTERNALS__.invoke=async (cmd,args)=>{
        if (cmd === 'get_config') {
          if (++configReads === 1) {
            calls.push([cmd,args]);
            throw 'Legacy source was unavailable';
          }
          const config=await baseInvoke(cmd,args);
          await new Promise(resolve => window.finishMigration=()=>{migrated=true;resolve()});
          return config;
        }
        if (cmd === 'list_instances') {
          if (!migrated) {
            calls.push([cmd,args]);
            return [];
          }
          const [old]=await baseInvoke(cmd,args);
          return [{...old, id:'legacy', name:'Migrated fixture'}];
        }
        return baseInvoke(cmd,args);
      };
    """)
    page.goto(URL)
    page.get_by_role('alert').filter(has_text='Legacy source was unavailable').wait_for()
    page.wait_for_function("count('list_instances')===1")
    page.get_by_role('main').get_by_role('button').click()
    page.wait_for_function("typeof finishMigration === 'function'")
    assert page.evaluate("count('list_instances')===1")
    page.evaluate("finishMigration()")
    page.get_by_role('button', name='Установки', exact=True).click()
    page.locator('.inst-main', has_text='Migrated fixture').wait_for()
    assert page.evaluate("count('list_instances')===2")


def main():
    if not (DIST / "index.html").is_file():
        raise SystemExit("Run pnpm build first")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            executable_path=os.environ.get("FRONTEND_CHROMIUM"), args=["--no-sandbox"],
        )
        for test in (
            test_custom_versions_and_first_neoforge_line, test_auth, test_update_scope, test_partial_catalog_updates, test_config_scope, test_close_flush, test_native_exit_flush, test_launcher_update_waits_for_settings,
            test_previous_update_error_is_dismissible, test_launcher_update_latest_result_and_changed_offer, test_stop_before_dispatch, test_stop_after_dispatch,
            test_relocated_data_surfaces_retry_and_loads_after_reconnect, test_legacy_migration_retry_lists_profiles_after_publication,
            test_failed_settings_blocks_play, test_benchmark_failed_launch_clears_lease,
            test_benchmark_rechecks_profile_edits_made_after_reservation_starts,
            test_scanner_keeps_findings_when_quarantine_fails, test_scanner_keeps_quarantine_when_scan_fails,
            test_scanner_separates_origin_from_detection,
            test_datapack_picker_keeps_profile_and_per_world_ownership, test_late_pack_versions_never_replace_current_project,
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
