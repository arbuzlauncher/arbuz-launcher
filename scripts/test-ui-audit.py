"""Offline production UI regressions for the December audit. Build first; no Tauri or network required."""
import os
import re
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

base = runpy.run_path(str(Path(__file__).with_name("test-frontend-ipc.py")))
SETUP = base["SETUP"] + """
window.configFilter=v=>v;
const call = window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke=async (cmd,args)=>{
  const v=await call(cmd,args);
  return cmd==='get_config' ? window.configFilter(v) : v;
};
"""
URL = base["URL"]


def case(browser, name, setup, run):
    if os.getenv("ARBUZ_UI_CASE") and run.__name__ not in os.environ["ARBUZ_UI_CASE"].split(","):
        return
    page = browser.new_page(viewport={"width": 960, "height": 600}, reduced_motion="reduce")
    page.set_default_timeout(6000)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.route("**/*", base["local_assets"])
    page.add_init_script(SETUP + "\n" + setup)
    try:
        page.goto(URL)
        run(page)
        assert not errors, errors
        print("PASS", name, flush=True)
    finally:
        page.close()


def hydration(p):
    expect(p.get_by_role("main")).to_have_attribute("aria-busy", "true")
    expect(p.locator("#sb")).to_have_count(0)
    p.wait_for_timeout(2750)  # startup timer is 2500 ms
    assert p.evaluate("!count('check_launcher_update') && !count('set_config')")
    p.evaluate("rejectConfig('temporary read error')")
    expect(p.get_by_role("alert")).to_contain_text("temporary read error")
    p.get_by_role("main").get_by_role("button").click()
    expect(p.locator("#sb")).to_be_visible()
    p.get_by_role("button", name="Настройки", exact=True).first.click()
    p.get_by_role("switch", name="Скрывать пустые профили").click()
    p.wait_for_function("count('set_config')>0")
    writes = p.evaluate("calls.filter(([cmd])=>cmd==='set_config').map(([,args])=>args)")
    assert len(writes) == 1 and writes[0]["fields"] == ["hideEmpty"], writes
    assert writes[0]["cfg"].get("checkLauncherUpdates") is False
    assert p.evaluate("count('check_launcher_update')===0")


def distinct_logs(p):
    base["profile"](p)
    base["tab"](p, "Логи")
    expect(p.get_by_role("button", name="Reset a")).to_be_visible()
    p.get_by_role("button", name="Собрать", exact=True).click()
    expect(p.locator(".logs-report")).to_have_value("report a")
    base["switch_b"](p)
    expect(p.get_by_role("button", name="Reset a")).to_have_count(0)
    expect(p.locator(".logs-report")).to_have_count(0)
    p.wait_for_function("typeof finishLogs==='function'")
    p.evaluate("finishLogs()")
    p.get_by_role("button", name="Копировать", exact=True).click()
    p.wait_for_function("window.copied==='report b'")
    expect(p.locator(".logs-report")).to_have_value("report b")
    p.locator('[data-plugin-el="titlebar.back"]').click()
    expect(p.locator(".screen-title")).to_have_text("Profile A")
    expect(p.get_by_role("button", name="Reset a")).to_be_visible()
    p.get_by_role("button", name="Memory a").click()
    expect(p.locator('.sd.on')).to_contain_text("Java")
    assert p.evaluate("count('log_apply_fix')===0")


def new_profile(p):
    p.get_by_role("button", name="Установки", exact=True).click()
    trigger = p.get_by_role("button", name="+ Новый профиль")
    trigger.click()
    dialog = p.get_by_role("dialog", name="Новый профиль")
    expect(dialog.locator('input')).to_be_focused()
    dialog.locator('input').fill("Fixture")
    dialog.get_by_role("button", name="Создать профиль").click()
    expect(dialog.get_by_role("button", name="Отмена")).to_be_disabled()
    p.keyboard.press("Escape")
    p.locator(".ov").evaluate("el=>el.click()")
    expect(dialog).to_be_visible()
    assert p.evaluate("count('create_instance')===1")
    p.evaluate("finishCreate()")
    expect(dialog).to_have_count(0)
    expect(p.locator(".inst-name").filter(has_text="Fixture")).to_be_visible()
    expect(trigger).to_be_focused()


def unknown_counts(p):
    expect(p.locator(".home-head")).to_be_visible()
    assert p.evaluate("!count('list_content') && !count('empty_content_profiles')")
    p.get_by_role("button", name="Установки", exact=True).click()
    p.wait_for_function("count('empty_content_profiles')===1")
    expect(p.locator(".inst-main").filter(has_text="Profile A")).to_be_visible()
    expect(p.locator(".inst-main").filter(has_text="Profile B")).to_have_count(0)
    expect(p.locator(".inst-main").filter(has_text="Played")).to_be_visible()
    assert p.evaluate("calls.find(c=>c[0]==='empty_content_profiles')[1].ids") == ['a', 'b']
    assert p.evaluate("!count('list_content') && !count('list_worlds')")


def onboarding(p):
    head = p.locator(".onb-head")
    expect(head).to_be_visible()
    assert head.evaluate("el=>el.getBoundingClientRect().top>=el.closest('.onb').getBoundingClientRect().top")
    last = p.locator(".onb-langs button").last
    last.scroll_into_view_if_needed()
    box = last.bounding_box()
    assert box["y"] >= 0 and box["y"]+box["height"] <= 601, box


def fresh_scroll(p):
    p.get_by_role("button", name="Установки", exact=True).click()
    expect(p.locator(".inst-main")).to_have_count(60)
    p.locator(".screen-scroll").evaluate("el=>el.scrollTop=5000")
    assert p.locator(".screen-scroll").evaluate("el=>el.scrollTop>1000")
    p.locator("#sb").get_by_role("button", name="Настройки", exact=True).click()
    expect(p.get_by_role("switch", name="Скрывать пустые профили")).to_be_attached()
    assert p.locator(".screen-scroll").evaluate("el=>el.scrollTop") == 0


def ai_recipient(p):
    p.wait_for_function("calls.some(([cmd,a])=>cmd==='plugin:event|listen'&&a.event==='game-exit')")
    p.evaluate("fire('game-exit',{id:'a',code:1})")
    expect(p.locator(".crash-ai .hint").first).to_contain_text("https://fixture.invalid")
    assert "secret-key" not in p.locator(".crash-ai .hint").first.inner_text()
    assert p.evaluate("count('ai_diagnose_crash')===0")
    p.locator(".crash-ai-head button").click()
    p.wait_for_function("count('ai_diagnose_crash')===1")
    assert p.evaluate("""calls.some(([cmd,a])=>cmd==='ai_diagnose_crash' &&
        a.id==='a' && a.provider==='custom' && a.baseUrl==='https://fixture.invalid/v1')""")


def dialog_focus(p):
    p.locator("#sb").get_by_role("button", name="Настройки", exact=True).click()
    trigger = p.locator(".theme-row").get_by_role("button", name="Настроить")
    trigger.click()
    editor = p.get_by_role("dialog", name="Своя тема")
    expect(editor).to_be_visible()
    opener = editor.locator(".cp-btn").first
    expect(opener).to_be_focused()
    p.keyboard.press("Shift+Tab")
    assert editor.evaluate("el=>el.contains(document.activeElement)")
    opener.press("Space")
    picker = p.locator(".cp-pop")
    expect(picker).to_be_visible()
    p.keyboard.press("Shift+Tab")
    assert picker.evaluate("el=>el.contains(document.activeElement)")
    p.keyboard.press("Escape")
    expect(picker).to_have_count(0)
    expect(editor).to_be_visible()
    expect(opener).to_be_focused()
    p.keyboard.press("Escape")
    expect(editor).to_have_count(0)
    expect(trigger).to_be_focused()


def world_keyboard(p):
    p.locator("#sb").get_by_role("button", name="Каталог", exact=True).click()
    p.get_by_role("button", name="Датапаки", exact=True).click()
    row = p.locator(".lr").filter(has_text="Keys fixture dp").first
    row.get_by_role("button", name="Установить", exact=True).press("Enter")
    choose = p.get_by_role("dialog", name="Куда установить?")
    choose.get_by_role("button", name="Profile A", exact=False).press("Enter")
    world = p.get_by_role("dialog", name="Выберите мир")
    button = world.get_by_role("button", name="World A")
    expect(button).to_be_focused()
    p.keyboard.press("Tab")
    expect(button).to_be_focused()
    button.press("Enter")
    p.wait_for_function("count('install_catalog_item')===1")
    assert p.evaluate("calls.some(([cmd,a])=>cmd==='install_catalog_item' && a.world==='wa' && a.instanceId==='a')")


def fresh_skin(p):
    p.locator("#sb").get_by_role("button", name="Аккаунты", exact=True).click()
    removed = p.locator(".acc-card").filter(has_text="To remove")
    p.wait_for_function("typeof oldSkin==='function'")
    removed.get_by_role("button", name="Удалить").click()
    p.get_by_role("alertdialog").get_by_role("button", name="Удалить").click()
    kept = p.locator(".acc-card").filter(has_text="Stays")
    style = kept.locator("[style*=background-image]").first
    expect(style).to_have_attribute("style", re.compile("new.png"))
    p.evaluate("async ()=>{oldSkin();await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}")
    expect(style).to_have_attribute("style", re.compile("new.png"))
    expect(removed).to_have_count(0)


def config_notification(p):
    p.locator("#sb").get_by_role("button", name="Настройки", exact=True).click()
    setting = p.get_by_role("switch", name="Скрывать пустые профили")
    expect(setting).to_have_attribute("aria-checked", "false")
    p.evaluate("fire('plugin-event',{event:'config.changed',payload:{}})")
    p.wait_for_function("refreshes.length===1")
    p.evaluate("fire('plugin-event',{event:'config.changed',payload:{}})")
    p.wait_for_function("refreshes.length===2")
    p.evaluate("refreshes[1](true)")
    expect(setting).to_have_attribute("aria-checked", "true")
    p.evaluate("async ()=>{refreshes[0](false);await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}")
    expect(setting).to_have_attribute("aria-checked", "true")
    assert p.evaluate("count('set_config')===0")


def failed_diagnosis(p):
    base["profile"](p)
    base["tab"](p, "Логи")
    expect(p.get_by_role("alert")).to_have_text("fixture read failure")
    expect(p.locator(".logs-ok")).to_have_count(0)
    p.get_by_role("button", name="Перепроверить").click()
    expect(p.get_by_role("alert")).to_have_count(0)
    expect(p.locator(".logs-ok")).to_have_count(0)
    expect(p.get_by_text("Свежий лог или краш-репорт не найден")).to_be_visible()


def main():
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.getenv("FRONTEND_CHROMIUM"))
        case(browser, "hydrate before editing/checking; retry; only edited field saved",
             "let first=true; configFilter=v=>{if(!first) return v;first=false;return new Promise((ok,err)=>window.rejectConfig=err);};", hydration)
        case(browser, "profile-scoped reports/actions, back, memory action", """
             const logs=id=>({found:true,file:'latest.log',journal:[],findings:[{id:'one',title:'Fixture '+id,severity:'warn',detail:'fixture',fixes:[
             {kind:'reset_java',label:'Reset '+id,value:null},{kind:'open_memory_settings',label:'Memory '+id,value:null}]}]});
             h.analyze_logs=({id})=>id==='a'?logs(id):new Promise(ok=>window.finishLogs=()=>ok(logs(id)));
             h.log_support_snapshot=({id})=>({token:'snapshot-'+id,text:'report '+id});
             Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{window.copied=text;}}});
             """, distinct_logs)
        case(browser, "no false cancellation or duplicate while creation is pending", """
             h.create_instance=({name})=>new Promise(r=>window.finishCreate=()=>r(profile('new',name)));
             h.list_mc_versions=()=>[{id:'1.21.1',kind:'release'}];
             """, new_profile)
        case(browser, "hide-empty keeps unknown profiles visible", """
             configFilter=v=>({...v,hideEmpty:true});
             h.list_instances=()=>[profile('a','Profile A'),profile('b','Profile B'),
                 {...profile('c','Played'),playtimeSec:1}];
             h.empty_content_profiles=()=>['b'];
             """, unknown_counts)
        case(browser, "first and last first-run controls reachable at minimum size", "configFilter=v=>({...v,onboarded:false});", onboarding)
        case(browser, "new settings route starts at top", "h.list_instances=()=>Array.from({length:60},(_,i)=>profile('i'+i,'Profile '+i));", fresh_scroll)
        case(browser, "AI disclosure identifies actual recipient and binds request", """
             configFilter=v=>({...v,aiProvider:'custom',aiBaseUrl:'https://fixture.invalid/v1'});
             h.diagnose_crash=()=>({found:false,excerpt:[],hints:[]});
             h.ai_diagnose_crash=()=>Promise.reject('fixture: no external AI calls');
             """, ai_recipient)
        case(browser, "theme editor and nested color controls trap and restore focus", "configFilter=v=>({...v,experimentalThemes:true,style:'custom'});", dialog_focus)
        case(browser, "world selection reachable and actionable using keyboard alone", """
             h.list_worlds=()=>[{name:'World A',dir:'wa',mode:'survival',lastPlayedMs:0}];
             h.search_catalog=({args})=>({total:1,hits:[{id:'p0',title:'Keys fixture '+args.kind,source:args.source,kind:args.kind,
             description:'mock',author:'test',loaders:[],categories:[],downloads:2,iconUrl:null,installed:false}]});
             h.install_catalog_item=()=>true;
             """, world_keyboard)
        case(browser, "older avatar request cannot overwrite account refresh", """
             const local=(id,name)=>({id,name,kind:'offline'});
             const face=url=>({url,width:64,height:64});
             let accounts=[local('left','To remove'),local('kept','Stays')];
             h.list_accounts=()=>accounts;
             h.remove_account=()=>{accounts=[accounts[1]];};
             h.account_skin=({id})=>id==='left'?Promise.resolve(null):accounts.length===2
                 ? new Promise(ok=>window.oldSkin=()=>ok(face('/old.png'))) : Promise.resolve(face('/new.png'));
             """, fresh_skin)
        case(browser, "older config notification cannot roll back a later read or echo writes", """
             let first=true; window.refreshes=[];
             configFilter=v=>{if(first){first=false;return {...v,hideEmpty:false};}
              return new Promise(ok=>refreshes.push(value=>ok({...v,hideEmpty:value})));};
             """, config_notification)
        case(browser, "failed and missing logs are not marked healthy", """
             let first=true;
             h.analyze_logs=()=>{if(first){first=false;return Promise.reject('fixture read failure');}
                 return {found:false,journal:[],findings:[]};};
             """, failed_diagnosis)
        browser.close()


if __name__ == "__main__":
    main()
