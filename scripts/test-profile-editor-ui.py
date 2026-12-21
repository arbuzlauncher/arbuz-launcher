"""Pack editor, export snapshot and AI builder regressions on the built UI.

Run after pnpm build. Chromium only sees local assets and mocked Tauri IPC.
"""
import os
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

base = runpy.run_path(str(Path(__file__).with_name("test-profile-workflows.py")))
mount, profile, tab, painted, switch_b = (base[k] for k in ("mount", "profile", "tab", "painted", "switch_b"))
AI = """
const orig = window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke = async (c,a) => {
  const r = await orig(c,a);
  return c === 'get_config' ? {...r, aiBuilder:true, aiPackLimit:3, aiPackSource:'modrinth', aiPackModel:'old'} : r;
};
h.ai_models = () => ['old','new'];
"""


def pack(browser, handlers):
    p = mount(browser, handlers)
    profile(p)
    tab(p, "Сборка")
    return p


def editor_acknowledgements(browser):
    p = pack(browser, """
      window.disk='{"n":0}';
      const doc = path => ({path,content:disk,hasBackup:true,size:7});
      h.read_pack_config = ({path}) => doc(path);
      h.save_pack_config = ({path,content}) => new Promise(ok => window.ack = () => {disk=content; ok(doc(path))});
      h.restore_pack_config = ({path}) => new Promise(ok => window.restored = () => {disk='{"n":-1}'; ok(doc(path))});
    """)
    p.locator(".pk-cfg-item").first.click()
    editor, save = p.get_by_role("textbox", name="Редактор конфига"), p.locator(".pk-editor-bar .pr")
    expect(editor).to_have_value('{"n":0}')
    editor.fill('{"n":1}'); save.click()
    p.wait_for_function("typeof ack === 'function'")
    editor.fill('{"n":0}')
    p.evaluate("ack()")
    expect(save).to_be_enabled()
    assert p.evaluate("disk") == '{"n":1}'
    save.click(); p.wait_for_function("count('save_pack_config') === 2")
    p.evaluate("ack()")
    expect(save).to_have_text("Сохранено")
    expect(save).to_be_disabled()
    assert p.evaluate("disk") == editor.input_value() == '{"n":0}'
    # A restore writes its backup to disk too. A new draft remains editable.
    p.get_by_role("button", name="Откатить", exact=True).click()
    p.wait_for_function("typeof restored === 'function'")
    editor.fill('{"n":9}'); editor.fill('{"n":0}'); p.evaluate("restored()")
    expect(save).to_be_enabled()
    assert p.evaluate("disk") == '{"n":-1}' and editor.input_value() == '{"n":0}'
    p.close()


def editor_drafts_and_late_reads(browser):
    p = pack(browser, """
      h.pack_configs=()=>['a.json','b.json','c.json'].map(path=>({path,size:2,kind:'json'}));
      const doc=path=>({path,content:'{}',hasBackup:false,size:2});
      h.read_pack_config=({path})=>path==='c.json'
        ? new Promise(ok=>window.lateRead=()=>ok(doc(path))) : doc(path);
    """)
    files = p.locator(".pk-cfg-item")
    e = p.get_by_role("textbox", name="Редактор конфига")
    files.nth(0).click(); e.fill('{"a":1}'); files.nth(0).click()
    expect(e).to_have_value('{"a":1}')
    assert p.evaluate("count('read_pack_config')") == 1
    files.nth(1).click(); e.fill('{"b":2}')
    files.nth(2).click(); p.wait_for_function("typeof lateRead==='function'")
    files.nth(0).click(); expect(e).to_have_value('{"a":1}')
    p.evaluate("lateRead()"); painted(p)
    expect(e).to_have_value('{"a":1}')
    files.nth(1).click(); expect(e).to_have_value('{"b":2}')
    assert p.evaluate("count('save_pack_config')") == 0
    p.close()


def manifest_snapshot_and_save_failure(browser):
    p = pack(browser, """
      window.info={id:'a',name:'Info a',manifest:{name:'Manifest a',version:'1.0',description:'',author:'',summary:'',icon:null},
                   mcVersion:'1.21.5',loader:'vanilla',mods:0,modsTotal:0,configs:0,sizeBytes:8};
      h.pack_info=()=>info;
      h.save_pack_info=({manifest})=>new Promise((ok,no)=>{
         window.ackSave=()=>{info={...info,manifest};ok(info)};
         window.failSave=()=>no('fixture: cannot save');});
      h['plugin:dialog|save']=({options})=>new Promise(ok=>window.chooseFile=()=>ok(options.defaultPath));
      h.export_pack=({manifest,dest})=>({files:3,bytes:15});
    """)
    ver = p.get_by_placeholder("1.0.0", exact=True)
    save = p.get_by_role("button", name="Сохранить сборку", exact=True)
    exp = p.get_by_role("button", name="Экспорт Modrinth .mrpack", exact=True)
    ver.fill("2.5"); expect(exp).to_be_disabled()
    expect(p.get_by_text("Сохраните изменения сборки перед экспортом.")).to_be_visible()
    save.click(); p.wait_for_function("typeof failSave==='function'"); expect(exp).to_be_disabled()
    p.evaluate("failSave()"); expect(save).to_be_enabled()
    expect(exp).to_be_disabled(); expect(ver).to_have_value("2.5")
    assert p.evaluate("count('plugin:dialog|save')") == 0
    save.click(); p.wait_for_function("count('save_pack_info')===2"); p.evaluate("ackSave()")
    expect(exp).to_be_enabled(); exp.click(); p.wait_for_function("typeof chooseFile==='function'")
    # Another edit lands on disk while the platform file chooser is open.
    p.evaluate("info = {...info, manifest:{...info.manifest,version:'3.0',name:'Later'}}; chooseFile()")
    p.wait_for_function("count('export_pack')===1")
    payload = p.evaluate("calls.find(c=>c[0]==='export_pack')[1]")
    assert payload["dest"].endswith("Manifest a-2.5.mrpack"), payload
    assert payload["manifest"]["version"] == "2.5" and payload["manifest"]["name"] == "Manifest a", payload
    p.close()


def installations_export_version(browser):
    p=mount(browser, """
      h['plugin:dialog|save']=({options})=>options.defaultPath;
      h.export_pack=({manifest,dest})=>({files:3,bytes:15});
    """)
    p.get_by_role("button", name="Установки", exact=True).click()
    p.locator("button.inst-more").first.click()
    p.get_by_role("button", name="Экспорт…", exact=True).click()
    p.get_by_role("button", name="CurseForge (.zip)", exact=True).click()
    p.wait_for_function("count('export_pack')===1")
    a = p.evaluate("calls.find(c=>c[0]==='export_pack')[1]")
    assert a["dest"].endswith(f'{a["manifest"]["name"]}-1.0.zip') and a["manifest"]["version"] == "1.0", a
    p.close()


def ai_preferences_and_keyboard(browser):
    p = mount(browser, AI + """
      h.ai_pack_plan=a=>new Promise((ok,no)=>window.finishPlan=()=>no('fixture (offline)'));
    """)
    p.get_by_role("button", name="Установки", exact=True).click()
    opener = p.get_by_role("button", name="ИИ-сборка", exact=True)
    opener.focus(); opener.press("Enter")
    dialog = p.get_by_role("dialog", name="ИИ-сборка", exact=True)
    prompt = dialog.get_by_label("Что за сборка?")
    expect(prompt).to_be_focused()
    submit = dialog.get_by_role("button", name="Составить сборку")
    p.keyboard.press("Shift+Tab"); expect(submit).to_be_focused()
    p.keyboard.press("Tab"); expect(prompt).to_be_focused()
    limit = dialog.get_by_label("Лимит модов")
    source = dialog.get_by_label("Источник модов")
    model = dialog.get_by_label("Модель ИИ")
    expect(limit).to_have_value("3"); expect(source).to_have_value("modrinth")
    prompt.fill("Offline fixture"); limit.fill("7"); source.select_option("curseforge"); model.select_option("new")
    expect(limit).to_have_value("7"); expect(source).to_have_value("curseforge")
    submit.click(); p.wait_for_function("typeof finishPlan==='function'")
    a = p.evaluate("calls.find(c=>c[0]==='ai_pack_plan')[1]")
    assert (a["limit"], a["source"], a["model"]) == (7,"curseforge","new"), a
    assert p.evaluate("count('ai_models')") == 1
    p.keyboard.press("Escape"); expect(dialog).to_be_visible()
    p.evaluate("finishPlan()"); expect(submit).to_be_enabled()
    p.keyboard.press("Escape"); expect(dialog).to_have_count(0); expect(opener).to_be_focused()
    opener.press("Enter"); expect(prompt).to_be_focused()
    expect(limit).to_have_value("3"); expect(source).to_have_value("modrinth"); expect(model).to_have_value("new")
    p.close()


def ai_stale_model_list_and_build_focus(browser):
    p = mount(browser, AI + """
      h.ai_models=()=>count('ai_models')===1 ? new Promise(ok=>window.oldList=()=>ok(['expired'])) : ['current'];
      h.ai_pack_plan=()=>({name:'One mod',summary:'Test',description:'Test',model:'fixture',
          mcVersion:'1.21.5',loader:'fabric',resourcepacks:[],shaders:[],skipped:[],
          mods:[{source:'modrinth',kind:'mod',id:'A',title:'A',author:'test',downloads:0,why:'test'}]});
      h.create_instance=()=>new Promise((ok,no)=>window.failCreate=()=>no('fixture: cannot create'));
    """)
    p.get_by_role("button", name="Установки", exact=True).click()
    opener = p.get_by_role("button", name="ИИ-сборка", exact=True)
    opener.focus(); opener.press("Enter"); p.wait_for_function("typeof oldList==='function'")
    p.keyboard.press("Escape"); expect(opener).to_be_focused(); opener.press("Enter")
    dialog = p.get_by_role("dialog")
    model = dialog.get_by_label("Модель ИИ")
    expect(model.locator("option[value=current]")).to_have_count(1)
    p.evaluate("oldList()"); painted(p)
    expect(model.locator("option[value=current]")).to_have_count(1)
    expect(model.locator("option[value=expired]")).to_have_count(0)
    dialog.get_by_label("Что за сборка?").fill("Offline fixture")
    dialog.get_by_role("button", name="Составить сборку").click()
    expect(dialog).to_have_accessible_name("План сборки")
    dialog.get_by_role("button", name="Создать профиль и поставить 1").click()
    expect(dialog).to_have_accessible_name("Ставлю сборку…")
    p.keyboard.press("Escape"); p.keyboard.press("Tab")
    expect(dialog).to_be_focused()
    p.evaluate("failCreate()")
    expect(dialog).to_have_accessible_name("План сборки")
    p.keyboard.press("Escape"); expect(opener).to_be_focused()
    p.close()


def editor_draft_survives_tab_remount_and_remains_profile_specific(browser):
    p = pack(browser, """
      window.configDisk = {a:'{"music":10}', b:'{"music":30}'};
      h.read_pack_config = ({id,path}) => ({path,content:configDisk[id],hasBackup:false,size:12});
      h.save_pack_config = ({id,path,content,expectedContent}) => {
        if (expectedContent !== configDisk[id]) throw new Error('test: missing baseline');
        configDisk[id] = content;
        return {path,content,hasBackup:true,size:12};
      };
    """)
    p.locator(".pk-cfg-item").first.click()
    editor = p.get_by_role("textbox", name="Редактор конфига")
    expect(editor).to_have_value('{"music":10}')
    editor.fill('{"music":70}')
    tab(p, "Обновления"); tab(p, "Сборка")
    p.locator(".pk-cfg-item").first.click()
    expect(editor).to_have_value('{"music":70}')
    switch_b(p)
    p.locator(".pk-cfg-item").first.click()
    expect(editor).to_have_value('{"music":30}')
    p.locator(".bottom-cur").click()
    p.locator(".bottom-pick").get_by_text("Profile A", exact=True).click()
    p.locator(".pk-cfg-item").first.click()
    expect(editor).to_have_value('{"music":70}')
    p.get_by_role("button", name="Сохранить",exact=True).click()
    p.wait_for_function("configDisk.a.includes('70') && count('save_pack_config')===1")
    tab(p, "Обновления"); tab(p, "Сборка")
    p.locator(".pk-cfg-item").first.click()
    expect(editor).to_have_value('{"music":70}')
    expect(p.get_by_role("button", name="Сохранено",exact=True)).to_be_disabled()
    p.close()


def editor_conflict_keeps_draft_until_user_reviews_disk(browser):
    p = pack(browser, """
      window.configDisk = '{"x":0,"y":0}';
      h.read_pack_config = ({path}) => ({path,content:configDisk,hasBackup:true,size:13});
      h.save_pack_config = ({path,content,expectedContent}) => {
        if (expectedContent !== configDisk) return Promise.reject('fixture: file changed on disk');
        configDisk = content;
        return {path,content,hasBackup:true,size:13};
      };
    """)
    p.locator(".pk-cfg-item").first.click()
    editor = p.get_by_role("textbox",name="Редактор конфига")
    editor.fill('{"x":1,"y":0}')
    p.evaluate("window.configDisk=JSON.stringify({x:0,y:2})")
    p.get_by_role("button",name="Сохранить",exact=True).click()
    expect(p.get_by_role("alert").filter(has_text="Черновик сохранён")).to_be_visible()
    expect(editor).to_have_value('{"x":1,"y":0}')
    expect(p.get_by_role("button",name="Сохранить",exact=True)).to_be_disabled()
    assert p.evaluate("configDisk===JSON.stringify({x:0,y:2})")
    p.get_by_text("Текущая версия на диске",exact=True).click()
    expect(p.locator(".pk-diff")).to_contain_text('{"x":0,"y":2}')
    p.get_by_role("button",name="Использовать текущую версию как основу, оставить черновик").click()
    expect(editor).to_have_value('{"x":1,"y":0}')
    editor.fill('{"x":1,"y":2}')
    p.get_by_role("button",name="Сохранить",exact=True).click()
    p.wait_for_function("configDisk===JSON.stringify({x:1,y:2}) && count('save_pack_config')===2")
    assert p.evaluate("calls.filter(c=>c[0]==='save_pack_config').map(c=>c[1].expectedContent)") == [
        '{"x":0,"y":0}', '{"x":0,"y":2}'
    ]
    p.close()


def editor_send_retains_original_folder_binding(browser):
    p = pack(browser, """
      window.currentFolder='/fixture-old-game';
      const original='{"n":0}';
      window.diskByFolder={'/fixture-old-game':original,'/fixture-new-game':original};
      const current=(id,name)=>({...profile(id,name),gameDir:id==='a'?currentFolder:null});
      const binding=()=>({gameDir:currentFolder,gameDirBinding:currentFolder.endsWith('old-game')?'old-root':'new-root'});
      const doc=path=>({path,content:diskByFolder[currentFolder],size:7,hasBackup:true,binding:binding()});
      h.list_instances=()=>[current('a','Profile A'),current('b','Profile B')];
      h.read_pack_config=({path})=>doc(path);
      window.validations=[];
      h.validate_pack_config=({content})=> content==='{"n":1}'
        ? new Promise(ok=>validations.push(()=>ok({ok:true,message:'ok'}))) : {ok:true,message:'ok'};
      h['plugin:dialog|open']=()=>'/fixture-new-game';
      h.set_instance_game_dir=({id,path})=>{currentFolder=path; return current(id,'Profile A');};
      h.save_pack_config=({path,content,expectedContent,expectedBinding})=>{
        if (JSON.stringify(binding())!==JSON.stringify(expectedBinding)) throw 'Папка игры изменилась.';
        if (diskByFolder[currentFolder]!==expectedContent) throw 'File changed';
        diskByFolder[currentFolder]=content;
        return doc(path);
      };
      h.restore_pack_config=({path,expectedBinding})=>{
        if (JSON.stringify(binding())!==JSON.stringify(expectedBinding)) throw 'Папка игры изменилась.';
        diskByFolder[currentFolder]=original;
        return doc(path);
      };
    """)
    p.locator(".pk-cfg-item").first.click()
    editor=p.get_by_role("textbox",name="Редактор конфига")
    editor.fill('{"n":1}')
    p.locator(".pk-editor-bar .pr").click()
    p.wait_for_function("validations.length>0")
    assert p.evaluate("count('save_pack_config')") == 0
    tab(p,"Общие")
    p.get_by_role("button",name="Выбрать папку",exact=True).click()
    expect(p.get_by_text("/fixture-new-game",exact=True)).to_be_visible()
    p.evaluate("validations.forEach(f=>f())")
    expect(p.locator(".toast")).to_have_text("Папка игры изменилась.")
    assert p.evaluate("calls.find(c=>c[0]==='save_pack_config')[1].expectedBinding") == {
        "gameDir":"/fixture-old-game","gameDirBinding":"old-root"}
    assert p.evaluate("Object.values(diskByFolder)") == ['{"n":0}','{"n":0}']

    tab(p,"Сборка")
    p.locator(".pk-cfg-item").first.click()
    expect(editor).to_have_value('{"n":0}')
    editor.fill('{"n":2}')
    p.locator(".pk-editor-bar .pr").click()
    p.wait_for_function("diskByFolder['/fixture-new-game']==='{\"n\":2}'")
    p.get_by_role("button",name="Откатить",exact=True).click()
    p.wait_for_function("count('restore_pack_config')===1 && diskByFolder['/fixture-new-game']==='{\"n\":0}'")
    assert p.evaluate("calls.find(c=>c[0]==='restore_pack_config')[1].expectedBinding") == {
        "gameDir":"/fixture-new-game","gameDirBinding":"new-root"}
    p.close()


def pack_metadata_read_failure_retries_without_default_form(browser):
    p = pack(browser, """
      window.manifestUnavailable=true;
      h.pack_info=({id})=>{
        if (manifestUnavailable) throw 'Не удалось прочитать pack.json';
        return {id,name:'Fixture',manifest:{name:'Manifest',version:'2.8',description:'Original text',author:'Source',
          summary:'',icon:null},mcVersion:'1.21.5',loader:'vanilla',mods:0,modsTotal:0,configs:0,sizeBytes:8};
      };
    """)
    expect(p.get_by_role("alert",name="",exact=True).filter(has_text="Не удалось загрузить сборку")).to_be_visible()
    expect(p.get_by_role("button",name="Сохранить сборку",exact=True)).to_have_count(0)
    p.evaluate("manifestUnavailable=false")
    p.get_by_role("button",name="Повторить",exact=True).click()
    expect(p.get_by_placeholder("1.0.0",exact=True)).to_have_value("2.8")
    assert p.evaluate("count('save_pack_info')") == 0
    p.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.getenv("FRONTEND_CHROMIUM"), args=["--no-sandbox"])
        for case in (editor_acknowledgements, editor_drafts_and_late_reads, editor_draft_survives_tab_remount_and_remains_profile_specific,
                     editor_conflict_keeps_draft_until_user_reviews_disk, editor_send_retains_original_folder_binding,
                     pack_metadata_read_failure_retries_without_default_form, manifest_snapshot_and_save_failure,
                     installations_export_version, ai_preferences_and_keyboard, ai_stale_model_list_and_build_focus):
            case(browser)
            print("PASS", case.__name__, flush=True)
        browser.close()
