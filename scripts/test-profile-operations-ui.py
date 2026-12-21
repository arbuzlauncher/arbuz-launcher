"""Round 3 profile operations: production React, offline Tauri and disk doubles."""
from pathlib import Path
import os
import runpy
from playwright.sync_api import expect, sync_playwright

helpers = runpy.run_path(str(Path(__file__).with_name("test-profile-workflows.py")))
mount, profile, tab, painted = (helpers[k] for k in ("mount", "profile", "tab", "painted"))
def button(page, name): return page.get_by_role('button', name=name, exact=True)


def delete_renamed(p):
    button(p, 'Установки').click()
    card = p.locator('.inst-card',has_text='Keep renamed profile')
    card.locator('.inst-more').click()
    button(card, 'Удалить').click()
    button(p.get_by_role('alertdialog'), 'Удалить').click()


def failed_delete_retries(browser):
    p = mount(browser, """
      window.diskName='Profile A'; window.writable=false;
      h.update_instance=({patch})=>{if(!writable)return Promise.reject('fixture: temporary read-only');diskName=patch.name};
      h.delete_instance=()=>Promise.reject('fixture: profile in use');
    """)
    profile(p)
    p.locator('input[value="Profile A"]').fill('Keep renamed profile')
    expect(p.locator('.toast')).to_contain_text('temporary read-only')
    delete_renamed(p); expect(p.locator('.toast')).to_contain_text('profile in use')
    p.evaluate("writable=true; fire('launcher-before-exit',45)")
    p.wait_for_function("count('launcher_exit_flush_result')===1")
    assert p.evaluate("diskName==='Keep renamed profile' && calls.find(c=>c[0]==='launcher_exit_flush_result')[1].saved===true")
    p.close()


def inflight_delete_serialization(browser):
    for success in (True, False):
        p = mount(browser, """
          window.diskName='Profile A';
          h.update_instance=({patch})=>count('update_instance')===1?new Promise((r,j)=>window.finishWrite=()=>j('write unavailable')):(diskName=patch.name);
          h.delete_instance=()=>new Promise((r,j)=>window.finishDelete=ok=>ok?r():j('delete unavailable'));
        """)
        profile(p); p.locator('input[value="Profile A"]').fill('Keep renamed profile')
        p.wait_for_function("typeof finishWrite==='function'"); delete_renamed(p)
        assert p.evaluate("count('delete_instance')===0")
        p.evaluate("finishWrite()"); p.wait_for_function("typeof finishDelete==='function'")
        p.evaluate("fire('launcher-before-exit',46)")
        painted(p); assert p.evaluate("count('launcher_exit_flush_result')===0")
        p.evaluate("ok=>finishDelete(ok)",success)
        p.wait_for_function("count('launcher_exit_flush_result')===1")
        assert p.evaluate("calls.find(c=>c[0]==='launcher_exit_flush_result')[1].saved===true")
        assert p.evaluate("diskName") == ('Profile A' if success else 'Keep renamed profile')
        expect(p.locator('.inst-main',has_text='Keep renamed profile')).to_have_count(0 if success else 1)
        p.close()


def imports_commit_once(browser):
    for surface in ('installs','catalog','remote'):
        p=mount(browser,"""
          window.listReads=0; h.list_instances=()=>++listReads===1?[profile('a','Profile A')]:Promise.reject('fixture: refresh offline');
          h['plugin:dialog|open']=()=>'/mock/pack.zip';
          h.import_pack=h.install_modpack=()=>profile('imported','Imported pack');
          h.list_modpack_versions=()=>[{id:'v1',name:'One',mcVersion:'1.21.5',loader:'fabric',date:''}];
          h.search_catalog=({args})=>({hits:args.kind==='pk'?[{id:'p',title:'Example Modpack',kind:'pk',source:'modrinth',
              author:'test',downloads:0,description:'',categories:[],loaders:[]}]:[],total:1});
        """)
        if surface=='installs':
            button(p,'Установки').click(); button(p,'Импорт CurseForge').click()
            expect(p.locator('.inst-card.on')).to_contain_text('Imported pack')
        else:
            button(p,'Каталог').click()
            if surface=='catalog': button(p,'.mrpack / .zip').click()
            else:
                p.locator('[data-k="btab-pk"]').click(); p.locator('.lr').get_by_role('button',name='Создать профиль',exact=True).click()
                button(p.get_by_role('dialog'),'Создать профиль').click()
            expect(p.get_by_label('Установить в')).to_have_value('imported')
            button(p,'Установки').click()
        expect(p.locator('.inst-main',has_text='Imported pack')).to_have_count(1)
        assert p.evaluate("count('import_pack')+count('install_modpack')===1 && listReads===1")
        p.close()


def stale_list_cannot_undo_import(browser):
    p=mount(browser,"""
      h.list_instances=()=> count('list_instances')===1?[profile('a','Profile A')]:new Promise(ok=>window.answerOldList=()=>ok([profile('a','Old A')]));
      h['plugin:dialog|open']=()=>'/mock/pack.zip';
      h.import_pack=()=>profile('imported','Imported during refresh');
    """)
    button(p,'Установки').click(); p.evaluate("fire('game-exit',{id:'a',code:0})")
    p.wait_for_function("typeof answerOldList==='function'")
    button(p,'Импорт CurseForge').click();expect(p.locator('.inst-card.on')).to_contain_text('Imported during refresh')
    p.evaluate('answerOldList()');painted(p)
    expect(p.locator('.inst-card.on')).to_contain_text('Imported during refresh')
    assert p.evaluate("count('import_pack')===1")
    p.close()


def config_writes_and_drafts(browser):
    p=mount(browser,"""
      window.disk = '{"n":0}'; window.archived=null;
      h.pack_configs=()=>['a.json','b.json'].map(path=>({path,size:7,kind:'json'}));
      h.read_pack_config=({path})=>({path,content:disk,hasBackup:true,size:7});
      h.validate_pack_config=()=>window.holdValidation ? new Promise(r=>window.approve=()=>r({ok:true,message:'ok'})) : {ok:true,message:'ok'};
      h.save_pack_config=({path,content})=>new Promise((r,j)=>window.finishSave=ok=>{if(!ok)return j('fixture: write failed');disk=content;r({path,content,hasBackup:true,size:7})});
      h.restore_pack_config=({path})=>new Promise(r=>window.finishRestore=()=>{disk='{}';r({path,content:disk,hasBackup:true,size:2})});
      h['plugin:dialog|save']=({options})=>options.defaultPath;
      h.export_pack=()=>{archived=disk;return {files:1,bytes:7}};
    """)
    profile(p); tab(p,'Сборка'); rows=p.locator('.pk-cfg-item');rows.first.click()
    editor=p.get_by_role('textbox',name='Редактор конфига');exp=button(p,'Экспорт Modrinth .mrpack')
    save=p.locator('.pk-editor-bar .pr')
    editor.fill('{"n":1}');rows.nth(1).click();expect(exp).to_be_disabled();rows.first.click();expect(editor).to_have_value('{"n":1}')
    p.evaluate('holdValidation=true');save.click();p.wait_for_function("typeof approve==='function'")
    expect(exp).to_be_disabled();p.evaluate('holdValidation=false;approve()');p.wait_for_function("typeof finishSave==='function'")
    expect(exp).to_be_disabled();p.evaluate('finishSave(false)');expect(p.locator('.toast')).to_contain_text('write failed');expect(exp).to_be_disabled()
    save.click();p.wait_for_function("count('save_pack_config')===2");p.evaluate('finishSave(true)')
    expect(exp).to_be_enabled(); exp.click();p.wait_for_function("archived!==null")
    assert p.evaluate("archived===disk && disk===JSON.stringify({n:1})")
    # Cross-screen export is also barred while the earlier request still owns the file.
    p.locator('.pk-editor-bar button').filter(has_text='Откатить').click()
    p.wait_for_function("typeof finishRestore==='function'"); expect(exp).to_be_disabled()
    button(p,'Установки').click();p.locator('button.inst-more').first.click();button(p,'Экспорт…').click()
    dialog=p.get_by_role('dialog',name='Экспорт профиля')
    button(dialog,'CurseForge (.zip)').click();expect(p.locator('.toast')).to_contain_text('Дождитесь')
    assert p.evaluate("count('export_pack')===1")
    p.evaluate('finishRestore()'); button(dialog,'CurseForge (.zip)').click()
    p.wait_for_function("count('export_pack')===2"); assert p.evaluate("archived==='{}'")
    p.close()

def import_and_export_focus(browser):
    p=mount(browser,"""
      h['plugin:dialog|open']=()=>'/mock/pack.zip';
      h.import_pack=()=>new Promise(ok=>window.done=()=>ok(profile('new','Imported')));
      h['plugin:dialog|save']=()=>new Promise(ok=>window.cancelExport=()=>ok(null));
    """)
    button(p,'Установки').click()
    for name in ('Импорт MultiMC/Prism','Импорт Modrinth'):
        opener=button(p,name);opener.focus();opener.press('Enter')
        d=p.get_by_role('dialog',name=name,exact=True)
        for key in ('Tab','Shift+Tab','Shift+Tab','Tab'):
            p.keyboard.press(key); assert d.evaluate('el=>el.contains(document.activeElement)')
        p.keyboard.press('Escape');expect(d).to_have_count(0);expect(opener).to_be_focused()
    button(p,'Импорт MultiMC/Prism').click()
    d=p.get_by_role('dialog',name='Импорт MultiMC/Prism');button(d,'Архив .zip').click()
    p.wait_for_function("typeof done==='function'");p.keyboard.press('Escape');expect(d).to_be_visible()
    p.evaluate('done()');expect(d).to_have_count(0);expect(button(p,'Импорт MultiMC/Prism')).to_be_focused()
    opener=p.locator('button.inst-more').first;opener.click();button(p,'Экспорт…').click()
    d=p.get_by_role('dialog',name='Экспорт профиля')
    p.keyboard.press('Shift+Tab');expect(button(d,'Закрыть')).to_be_focused()
    button(d,'CurseForge (.zip)').click();p.wait_for_function("typeof cancelExport==='function'")
    p.keyboard.press('Escape');expect(d).to_be_visible();p.evaluate('cancelExport()');expect(button(d,'Закрыть')).to_be_enabled()
    p.keyboard.press('Escape');expect(d).to_have_count(0);expect(opener).to_be_focused();p.close()


def server_pins(browser):
    p=mount(browser,"""
      h.list_instances=()=>[{...profile('a','Profile A'),loader:'fabric',loaderVersion:'0.16.4'}];
      h['plugin:dialog|save']=()=>'/mock/server.zip';h.build_server_pack=()=>({files:3,bytes:100});
    """)
    profile(p);tab(p,'Сборка');card=p.locator('.pk-card',has_text='Серверный пак')
    kind=card.locator('select');v=card.get_by_placeholder('например, 0.15.11')
    mc=card.locator('input').first
    kind.select_option('forge');expect(v).to_have_value('')
    button(card,'Собрать серверный пак').click();p.wait_for_function("count('build_server_pack')===1")
    assert p.evaluate("calls.find(c=>c[0]==='build_server_pack')[1].loaderVersion===null")
    v.fill('55.1.0'); kind.select_option('fabric');expect(v).to_have_value('0.16.4')
    mc.fill('1.20.1');expect(v).to_have_value('');v.fill('0.15.1')
    kind.select_option('forge');expect(v).to_have_value('');mc.fill('1.21.5');expect(v).to_have_value('55.1.0')
    button(card,'Собрать серверный пак').click();p.wait_for_function("count('build_server_pack')===2")
    assert p.evaluate("calls.filter(c=>c[0]==='build_server_pack')[1][1].loaderVersion==='55.1.0'")
    p.close()

def curseforge_filters(browser):
    p=mount(browser,"")
    button(p,'Каталог').click(); cat=p.get_by_role('checkbox',name='Оптимизация',exact=True)
    fabric=p.get_by_role('checkbox',name='Fabric',exact=True);forge=p.get_by_role('checkbox',name='Forge',exact=True)
    cat.click(); fabric.click();forge.click()
    p.wait_for_function("calls.some(([n,a])=>n==='search_catalog' && a.args.categories.length===1 && a.args.loaders.length===2)")
    button(p,'CurseForge').click();expect(cat).to_have_count(0)
    expect(fabric).to_be_checked();expect(forge).not_to_be_checked()
    forge.click();expect(forge).to_be_checked();expect(fabric).not_to_be_checked()
    p.wait_for_function("calls.some(([n,a])=>n==='search_catalog' && a.args.source==='curseforge' && !a.args.categories.length && a.args.loaders.join()==='Forge')")
    button(p,'Датапаки').click()
    p.wait_for_function("calls.some(([n,a])=>n==='search_catalog' && a.args.source==='curseforge' && a.args.kind==='dp' && !a.args.loaders.length)")
    button(p,'Modrinth').click();expect(cat).not_to_be_checked()
    p.close()


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get('FRONTEND_CHROMIUM'),args=['--no-sandbox'])
        for check in [failed_delete_retries, inflight_delete_serialization, imports_commit_once, stale_list_cannot_undo_import,
                      config_writes_and_drafts, import_and_export_focus, server_pins, curseforge_filters]:
            check(browser)
            print('PASS', check.__name__, flush=True)
        browser.close()
