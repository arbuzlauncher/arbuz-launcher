"""Offline production UI regressions for async profile workflows, pack creation, and editing.

Run after pnpm build. Mock both IPC and network via the same harness as test-frontend-ipc.
Set FRONTEND_CHROMIUM to a known Chromium binary if not using Playwright's default.
"""
import os
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

base = runpy.run_path(str(Path(__file__).with_name("test-frontend-ipc.py")))
profile, tab, switch_b = (base[key] for key in ("profile", "tab", "switch_b"))


def mount(browser, handlers):
    p = browser.new_page(viewport={"width": 1280, "height": 800}, reduced_motion="reduce")
    p.set_default_timeout(7000)
    p.route("**/*", base["local_assets"])
    p.add_init_script(base["SETUP"] + "\n" + handlers)
    p.goto(base["URL"])
    return p


def painted(page):
    page.evaluate("()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))")


def console_scope(browser):
    p = mount(browser, """h.read_game_log=({id})=>id==='a'?new Promise(r=>window.finishA=()=>r(['LOG-A'])):['LOG-B'];
      Object.defineProperty(navigator,'clipboard',{value:{writeText:async t=>{window.copied=t}}});""")
    profile(p); tab(p, "Консоль"); p.wait_for_function('typeof finishA==="function"'); switch_b(p)
    expect(p.locator(".con-body")).to_contain_text("LOG-B")
    p.evaluate("finishA()"); painted(p)
    expect(p.locator(".con-body")).not_to_contain_text("LOG-A")
    p.get_by_role("button", name="Копировать", exact=True).click()
    assert p.evaluate("copied") == "LOG-B"
    p.close()


def gallery_scope(browser):
    p = mount(browser, """h.list_screenshots=({id})=>id==='a'?new Promise(r=>window.finishA=()=>r([{file:'world-a.png',size:1,modified:0}])):[{file:'world-b.png',size:1,modified:0}];""")
    profile(p); tab(p, "Скриншоты"); p.wait_for_function('typeof finishA==="function"'); switch_b(p)
    expect(p.locator('[title="world-b.png"]')).to_be_visible()
    p.evaluate("finishA()"); painted(p)
    expect(p.locator('[title="world-a.png"]')).to_have_count(0)
    p.locator('[title="world-b.png"]').click()
    assert p.evaluate("calls.filter(c=>c[0]==='open_screenshot').map(c=>c[1])") == [{"id": "b", "file": "world-b.png"}]
    p.close()


def dependency_scope(browser):
    init = """h.ai_dependency_plan=({id})=>new Promise(r=>window.finishDeps=()=>r({note:'Found one update',
      updates:[{file:'fixture.jar',name:'Fixture',newVersion:'v2'}],issues:[]}));"""
    for switch_before_answer in (False, True):
        p = mount(browser, init)
        profile(p); tab(p, "Контент")
        p.get_by_role("button", name="ИИ: зависимости", exact=True).click()
        p.wait_for_function('typeof finishDeps==="function"')
        if not switch_before_answer:
            switch_b(p); p.evaluate("finishDeps()")
        else:
            p.evaluate("finishDeps()")
            expect(p.get_by_role("alertdialog")).to_contain_text("Profile A")
            # Navigate while an external route change is pending, without dismissing the modal by hand.
            p.locator(".bottom-cur").evaluate("el=>el.click()")
            p.locator(".bottom-pick").get_by_text("Profile B", exact=True).evaluate("el=>el.click()")
        expect(p.locator(".screen-title")).to_have_text("Profile B")
        painted(p)
        expect(p.get_by_role("alertdialog")).to_have_count(0)
        assert p.evaluate("count('apply_updates')") == 0
        p.close()


def updates_keep_the_exact_displayed_candidate(browser):
    p = mount(browser, """
      window.latestFixture='v2';
      h.check_updates=()=>{
        const file='resourcepacks/art.zip';
        return {updates:[{file,name:'Art',newVersion:latestFixture,choice:{file,source:'curseforge',
        projectId:'777',currentVersionId:'1000',currentSha1:'known',versionId:latestFixture}}],errors:[]};
      };
      h.apply_updates=({selected})=>{window.appliedChoice=selected;return selected.length;};
    """)
    profile(p)
    tab(p, 'Обновления')
    p.get_by_role('button',name='Обновить моды',exact=True).click()
    expect(p.locator('.upd-row')).to_contain_text('v2')
    p.evaluate("window.latestFixture='v3'")
    expect(p.locator('.upd-row')).not_to_contain_text('v3')
    p.get_by_role('button',name='Обновить выбранные (1)',exact=True).click()
    p.wait_for_function("count('apply_updates')===1 && appliedChoice[0].versionId==='v2'")
    expect(p.locator('.upd-row')).to_contain_text('v3')
    p.close()


def content_icons_load_after_rows_and_do_not_leak_between_profiles(browser):
    p = mount(browser, """
      const mod = (name, projectId, extra={}) => ({
        file:'mods/'+name+'.jar',name,version:'v123',kind:'mod',sizeBytes:12,enabled:true,
        source:'modrinth',projectId,icon:null,iconUrl:null,isolated:false,...extra,
      });
      h.list_content=({id,deferIcons})=>{
        if (!deferIcons) throw Error('local rows must not wait for the CDN');
        return id==='a' ? [mod('Alpha','same'),mod('Beta','same'),mod('Local','local',{icon:'/cache/test.png'}),
          mod('Other','foreign',{source:'curseforge'}),mod('Pack','pack',{kind:'rp'})] : [mod('Gamma','new')];
      };
      window.iconReplies = {};
      h.content_project_icons=({ids})=>new Promise(resolve=>iconReplies[ids.join(',')]=resolve);
    """)
    profile(p); tab(p, "Контент")
    rows = p.locator("tbody tr")
    expect(rows).to_have_count(4)
    p.wait_for_function("typeof iconReplies.same === 'function'")
    query = p.get_by_placeholder("Поиск по установленному…")
    query.fill("MODS/ALPHA")
    expect(rows).to_have_count(1)
    query.fill("V123")
    expect(rows).to_have_count(4)
    query.fill("")
    assert p.evaluate("count('content_project_icons')") == 1
    switch_b(p)
    expect(rows).to_have_count(1)
    expect(rows.first).to_contain_text("Gamma")
    p.wait_for_function("typeof iconReplies.new === 'function'")
    p.evaluate("iconReplies.same({same:'/builtin/avatars/a1.svg'})")
    painted(p)
    expect(rows.locator("img.mi")).to_have_count(0)
    p.evaluate("iconReplies.new({new:'/builtin/avatars/a2.svg'})")
    expect(rows.locator("img.mi")).to_have_attribute("src", "/builtin/avatars/a2.svg")
    p.locator(".bottom-cur").click()
    p.locator(".bottom-pick").get_by_text("Profile A", exact=True).click()
    expect(rows.locator("img.mi[src='/builtin/avatars/a1.svg']")).to_have_count(2)
    assert p.evaluate("count('content_project_icons')") == 2
    p.close()


def icon_batches_drop_unmounted_work_and_keep_offline_rows(browser):
    p = mount(browser, """
      h.list_content=()=>Array.from({length:215},(_,i)=>({file:'mods/x'+i+'.jar',name:'Mod '+i,version:'v1',
        kind:'mod',sizeBytes:10,enabled:true,source:'modrinth',projectId:'id'+i}));
      window.iconJobs=[];
      h.content_project_icons=({ids})=>new Promise((resolve,reject)=>iconJobs.push({ids,resolve,reject}));
    """)
    profile(p); tab(p, "Контент")
    expect(p.locator("tbody tr")).to_have_count(215)
    p.wait_for_function("iconJobs.length===2")
    assert p.evaluate("iconJobs.map(j=>j.ids.length)") == [100, 100]
    query = p.get_by_placeholder("Поиск по установленному…")
    query.fill("MOD 100")
    expect(p.locator("tbody tr")).to_have_count(1)
    painted(p)
    p.evaluate("iconJobs[0].resolve({}); iconJobs[1].reject('offline')")
    painted(p)
    assert p.evaluate("iconJobs.length") == 2
    expect(p.locator('tbody .mi')).to_have_text("M")
    expect(p.locator("tbody tr")).to_contain_text("Mod 100")
    p.close()


def content_delete_physical_row(browser):
    p = mount(browser, """
      window.rows=[true,false].map(enabled=>({file:'resourcepacks/art.zip',
        name:enabled?'Active artwork':'Disabled artwork', version:'', kind:'rp',
        sizeBytes:10, enabled, sha1:'', icon:null, iconUrl:null, isolated:false}));
      h.list_content=()=>rows;
      h.remove_content=({id,file,enabled})=>{window.rows=rows.filter(r=>r.file!==file || r.enabled!==enabled);};
    """)
    profile(p); tab(p, "Контент")
    p.get_by_role("button", name="Ресурспаки", exact=True).click()
    disabled = p.locator("tr").filter(has_text="Disabled artwork")
    disabled.get_by_role("button", name="Удалить", exact=True).click()
    expect(disabled).to_have_count(0)
    expect(p.locator("tr").filter(has_text="Active artwork")).to_have_count(1)
    assert p.evaluate("calls.filter(c=>c[0]==='remove_content').map(c=>c[1])") == [
        {"id":"a","file":"resourcepacks/art.zip","enabled":False}
    ]
    p.close()



def saved_list_failures_are_reported_with_usable_rows_and_retry(browser):
    p = mount(browser, """
      window.goodList={id:'healthy',name:'Healthy snapshot',created:1,mcVersion:'1.21.1',
        loader:'Fabric',mods:[{source:'modrinth',kind:'rp',name:'Fixture',projectId:'test',version:'1',
        versionId:'pinned',enabled:true}]};
      h.modlists_list=()=>Promise.reject('cannot open list directory');
    """)
    profile(p); tab(p, "Контент")
    p.get_by_role("button", name="Списки", exact=True).click()
    panel = p.locator(".modlists-panel")
    expect(panel.get_by_role("alert")).to_contain_text("cannot open list directory")
    expect(panel.get_by_text("Списков пока нет.", exact=False)).to_have_count(0)
    p.evaluate("() => {h.modlists_list=()=>({lists:[goodList],errors:['damaged-list.json']});}")
    panel.get_by_role("button", name="Повторить").click()
    expect(panel.get_by_role("alert")).to_contain_text("damaged-list.json")
    expect(panel.get_by_text("Healthy snapshot")).to_be_visible()
    expect(panel.get_by_role("button", name="Установить")).to_be_enabled()
    p.evaluate("() => {h.modlists_list=()=>({lists:[goodList],errors:[]});}")
    panel.get_by_role("button", name="Повторить").click()
    expect(panel.get_by_role("alert")).to_have_count(0)
    expect(panel.get_by_text("Healthy snapshot")).to_be_visible()
    p.close()


def ftb_preview_can_be_selected_without_replacing_stable_default(browser):
    p = mount(browser, """
      h.search_catalog=({args})=>({total:1,hits:[{id:'123',title:'Mixed releases',source:args.source,
        kind:args.kind,description:'Fixture',author:'QA',loaders:[],categories:[],versions:['1.21.1'],
        downloads:0,iconUrl:null,installed:false}]});
      h.list_modpack_versions=()=>[
        {id:'123-v1',name:'Stable snapshot',mcVersion:'1.20.1',loader:'Fabric',date:'',channel:'release'},
        {id:'123-v2',name:'Preview snapshot',mcVersion:'1.21.1',loader:'Fabric',date:'',channel:'beta'}];
      h.install_modpack=()=>profile('c','Preview installed');
      h.list_instances=()=>[profile('a','Profile A'),profile('b','Profile B')];
    """)
    p.get_by_role("button", name="Каталог", exact=True).click()
    p.get_by_role("button", name="FTB", exact=True).click()
    p.locator(".lr").get_by_role("button", name="Создать профиль", exact=True).click()
    dialog = p.get_by_role("dialog", name="Версия сборки")
    stable = dialog.get_by_role("button", name="Stable snapshot", exact=False)
    preview = dialog.get_by_role("button", name="Preview snapshot", exact=False)
    expect(stable).to_have_attribute("aria-pressed", "true")
    expect(preview).to_have_attribute("aria-pressed", "false")
    expect(preview).to_contain_text("beta")
    preview.click()
    expect(preview).to_have_attribute("aria-pressed", "true")
    dialog.locator(".btn.pr").click()
    p.wait_for_function("count('install_modpack')===1")
    assert p.evaluate("calls.find(([cmd])=>cmd==='install_modpack')[1]") == {
        "source": "ftb", "projectId": "123", "versionId": "123-v2"
    }
    p.close()

def tab_scans_and_ram_are_on_demand(browser):
    p = mount(browser, """
        h.enabled_mod_count=()=>new Promise(resolve=>window.finishCount=()=>resolve(64));
        h.check_updates=()=>({updates:[],errors:[]});
    """)
    profile(p)
    tab(p, "Обновления")
    p.get_by_role("button", name="Обновить моды", exact=True).click()
    expect(p.get_by_text("Обновлений нет", exact=False)).to_be_visible()
    tab(p, "Java и память")
    suggest = p.get_by_role("button", name="Подобрать по модам")
    assert p.evaluate("!count('enabled_mod_count') && !count('list_worlds') && !count('list_content')")
    suggest.click()
    expect(suggest).to_be_disabled()
    switch_b(p)
    p.evaluate("finishCount()")
    expect(suggest).to_be_enabled()
    assert p.evaluate("!count('update_instance')")
    suggest.click()
    p.wait_for_function("count('enabled_mod_count')===2")
    p.evaluate("finishCount()")
    p.wait_for_function("count('update_instance')===1")
    args = p.evaluate("calls.find(c=>c[0]==='update_instance')[1]")
    assert args["id"] == "b" and args["patch"]["ramMaxMb"] == 5120, args
    assert p.evaluate("!count('list_content') && !count('list_worlds')")
    tab(p, "Миры")
    expect(p.get_by_text("Миров пока нет.", exact=False)).to_be_visible()
    assert p.evaluate("count('list_worlds')===1 && !count('list_content')")
    tab(p, "Контент")
    expect(p.get_by_text("Здесь пока пусто.", exact=False)).to_be_visible()
    assert p.evaluate("count('list_worlds')===1 && count('list_content')===1")
    p.close()


def independent_worlds(browser):
    p = mount(browser, """h.list_worlds=()=>[{name:'Not empty',mode:'survival',dir:'world-ok',lastPlayedMs:1}];
        h.list_content=()=>Promise.reject('transient content read failure');""")
    profile(p); tab(p, "Миры")
    expect(p.get_by_text("Not empty", exact=True)).to_be_visible()
    expect(p.get_by_text("Миров пока нет.", exact=False)).to_have_count(0)
    tab(p, "Контент")
    expect(p.get_by_role("alert")).to_contain_text("transient content read failure")
    p.close()
    p = mount(browser, """h.list_worlds=()=>Promise.reject('cannot read worlds');""")
    profile(p); tab(p, "Миры")
    expect(p.get_by_role("alert")).to_contain_text("cannot read worlds")
    expect(p.get_by_text("Миров пока нет.", exact=False)).to_have_count(0)
    p.evaluate("() => {h.list_worlds=()=>[]}")
    p.get_by_role("button", name="Повторить").click()
    expect(p.get_by_text("Миров пока нет.", exact=False)).to_be_visible()
    p.close()


def ai_pack_retries(browser):
    base_handlers = """
      const wrap=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await wrap(cmd,args);return cmd==='get_config'?{...a,aiBuilder:true}:a;};
      window.fixturePlan={name:'Expected two mods',summary:'must contain A and B',description:'deterministic',
        model:'fixture',mcVersion:'1.21.5',loader:'fabric',resourcepacks:[],shaders:[],skipped:[],
        mods:['A','B'].map(id=>({source:'modrinth',kind:'mod',id,title:id,author:'fixture',downloads:10,why:'test'}))};
      h.ai_pack_plan=()=>fixturePlan;h.create_instance=()=>{const inst=profile('c',fixturePlan.name);
        h.list_instances=()=>[profile('a','Profile A'),profile('b','Profile B'),inst];return inst};
    """
    for initial, expected_remaining in (("false", ["A", "B"]), ("args.projectId==='A'", ["B"])):
        p = mount(browser, base_handlers + "\nh.install_catalog_item=args=>(" + initial + ") ? 1 : Promise.reject('fixture offline');")
        p.get_by_role("button", name="Установки", exact=True).click()
        p.get_by_role("button", name="ИИ-сборка", exact=True).click()
        p.locator(".ai-prompt").fill("Нужны два мода")
        p.get_by_role("button", name="Составить сборку", exact=True).click()
        p.get_by_role("button", name="Создать профиль и поставить 2").click()
        expect(p.get_by_text("Сборка не завершена", exact=True)).to_be_visible()
        assert p.evaluate("count('save_pack_info')") == 0
        expect(p.get_by_role("alert")).to_contain_text("fixture offline")
        assert p.evaluate("count('install_catalog_item')") == 2
        p.evaluate("() => {h.install_catalog_item=()=>1; h.save_pack_info=()=>Promise.reject('fixture metadata error')}")
        p.get_by_role("button", name="Повторить").click()
        expect(p.get_by_role("alert")).to_contain_text("fixture metadata error")
        retried = p.evaluate("calls.filter(c=>c[0]==='install_catalog_item').slice(2).map(c=>c[1].projectId)")
        assert retried == expected_remaining, retried
        p.evaluate("() => {h.save_pack_info=()=>({})}")
        p.get_by_role("button", name="Повторить").click()
        expect(p.locator(".toast")).to_have_text("Сборка готова: Expected two mods")
        assert p.evaluate("count('create_instance')") == 1
        assert p.evaluate("count('install_catalog_item')") == 2 + len(expected_remaining)
        assert p.evaluate("count('save_pack_info')") == 2
        p.close()


def manifest_revision(browser):
    p = mount(browser, """h.save_pack_info=({manifest})=>new Promise(r=>window.completeSave=()=>r({manifest,id:'a',
      name:manifest.name,mcVersion:'1.21.5',loader:'vanilla',mods:0,modsTotal:0,configs:0,sizeBytes:99}));""")
    profile(p); tab(p, "Сборка")
    inp = p.get_by_placeholder("Полное описание", exact=False)
    inp.fill("first"); p.get_by_role("button", name="Сохранить сборку").click()
    inp.fill("second"); p.evaluate("completeSave()")
    expect(p.locator(".toast")).to_have_text("Сборка сохранена")
    expect(inp).to_have_value("second")
    p.close()


def validation(browser):
    p = mount(browser, """h.validate_pack=()=>count('validate_pack')===1?[]:Promise.reject('temporary check error');""")
    profile(p); tab(p, "Сборка")
    btn = p.get_by_role("button", name="Проверить", exact=True)
    btn.click(); expect(p.locator(".pk-ok")).to_be_visible(); btn.click()
    expect(p.get_by_role("alert")).to_contain_text("temporary check error")
    expect(p.locator(".pk-ok")).to_have_count(0)
    p.close()


def keyboard(browser):
    p = mount(browser, """h.read_pack_config=({path})=>({path,content:'line1\\nline2',hasBackup:false,size:11});""")
    profile(p); tab(p, "Сборка"); p.locator(".pk-cfg-item").first.click()
    e = p.locator(".pk-code"); expect(e).to_have_value("line1\nline2")
    e.press("Control+a"); e.press("Shift+Tab"); expect(e).to_have_value("line1\nline2")
    e.press("Control+a"); e.press("Tab"); expect(e).to_have_value("  line1\n  line2")
    e.press("Control+a"); e.press("Shift+Tab"); expect(e).to_have_value("line1\nline2")
    e.press("Escape"); p.keyboard.press("Tab"); expect(e).not_to_be_focused()
    p.close()


def pack_versions_report_failure_and_retry_in_place(browser):
    p = mount(browser, """
      h.search_catalog=({args})=>({total:1,hits:[{id:'p0',title:'Fixture pack',source:args.source,
        kind:'pk',description:'mock',author:'test',loaders:[],categories:[],versions:['1.21.1'],downloads:2,iconUrl:null,installed:false}]});
      h.list_modpack_versions=()=>count('list_modpack_versions') === 1
        ? Promise.reject('temporary provider request failure')
        : [{id:'v2',name:'Recovered release',mcVersion:'1.21.1',loader:'Fabric',date:'',channel:'release'}];
    """)
    p.get_by_role('button',name='Каталог',exact=True).click()
    p.get_by_role('button',name='FTB',exact=True).click()
    p.locator(".lr").get_by_role('button',name='Создать профиль',exact=True).click()
    picker = p.get_by_role('dialog',name='Версия сборки')
    expect(picker.get_by_role("alert")).to_contain_text("temporary provider request failure")
    expect(picker.get_by_text("Подходящих версий не нашлось")).to_have_count(0)
    picker.get_by_role("button",name="Повторить").click()
    expect(picker.get_by_text("Recovered release")).to_be_visible()
    expect(picker.get_by_role("alert")).to_have_count(0)
    assert p.evaluate("count('list_modpack_versions')") == 2
    p.close()


def pending_full_pack_update_survives_tab_remount_and_drops_stale_choice(browser):
    p = mount(browser, """
      const basis={profileId:'a',source:'modrinth',projectId:'a',currentVersionId:'v1',
        mcVersion:'1.21.5',loader:'vanilla',loaderVersion:null,gameDir:null};
      h.pack_update=()=>({versionId:'v2',versionName:'Two',changelog:'',date:'',basis});
      h.apply_pack_update=({id})=>new Promise(r=>window.finishPack=()=>r(
        {...profile(id,'Profile A'),pack:{source:'modrinth',projectId:id,versionId:'v2',versionName:'Two'}}
      ));
    """)
    profile(p); tab(p,'Обновления')
    check=p.get_by_role('button',name='Проверить обновления сборки')
    apply=p.get_by_role('button',name='Обновить сборку до Two')
    check.click(); apply.click()
    p.wait_for_function("typeof finishPack==='function'")
    args = p.evaluate("calls.find(c=>c[0]==='apply_pack_update')[1]")
    assert (args['id'],args['versionId'],args['basis']['currentVersionId']) == ('a','v2','v1')
    tab(p,'Сборка'); tab(p,'Обновления')
    expect(check).to_be_disabled()
    expect(apply).to_have_count(0)
    p.evaluate("finishPack()")
    expect(p.get_by_text('Версия сборки: Two',exact=True)).to_be_visible()
    expect(check).to_be_enabled()
    check.click()
    expect(check).to_be_enabled()
    expect(apply).to_have_count(0)
    assert p.evaluate("count('pack_update')===2 && count('apply_pack_update')===1")
    p.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.getenv("FRONTEND_CHROMIUM"), args=["--no-sandbox"])
        for case in (console_scope, gallery_scope, dependency_scope, updates_keep_the_exact_displayed_candidate, pending_full_pack_update_survives_tab_remount_and_drops_stale_choice,
                     pack_versions_report_failure_and_retry_in_place, content_delete_physical_row,
                     content_icons_load_after_rows_and_do_not_leak_between_profiles,
                     icon_batches_drop_unmounted_work_and_keep_offline_rows,
                     saved_list_failures_are_reported_with_usable_rows_and_retry,
                     ftb_preview_can_be_selected_without_replacing_stable_default, independent_worlds,
                     tab_scans_and_ram_are_on_demand,
                     ai_pack_retries, manifest_revision, validation, keyboard):
            case(browser)
            print("PASS", case.__name__, flush=True)
        browser.close()
