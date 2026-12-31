"""Offline R4 desktop regressions. Run after production build; optional TAURI_DRAG_JS
points at the pinned Tauri crate's src/window/scripts/drag.js for a platform-script replay.
All dialogs, IPC, provider data and network are mocked."""
import os
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

helpers = runpy.run_path(str(Path(__file__).with_name("test-profile-workflows.py")))
mount, profile, painted = [helpers[k] for k in ("mount", "profile", "painted")]


def button(p, label):
    return p.get_by_role('button', name=label, exact=True)


def same_loader(browser):
    p = mount(browser, """
      h.list_instances=()=>[{...profile('a','Profile A'),loader:'fabric',loaderVersion:'0.16.4'}];
      h.list_loader_versions=()=>['0.17.3','0.16.4'];h.update_instance=()=>{};
    """)
    profile(p)
    version = p.locator('select').filter(has=p.locator('option[value="0.16.4"]'))
    expect(version).to_have_value('0.16.4')
    fabric = button(p,'Fabric'); fabric.click(); fabric.focus(); fabric.press('Enter')
    expect(version).to_have_value('0.16.4')
    p.wait_for_timeout(400)  # idle past the profile's debounced disk write
    assert p.evaluate("count('update_instance')") == 0
    button(p,'Forge').click()
    p.wait_for_function("count('update_instance')===1")
    assert p.evaluate("calls.find(c=>c[0]==='update_instance')[1].patch")=={'loader':'forge','loaderVersion':None}
    p.close()


def settings_io(browser):
    for rejected in (False, True):
        p = mount(browser, """
          window.disk='initial';window.exports=[];
          const inv=__TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await inv(cmd,args);if(cmd==='get_config')window.original=a;return a;};
          h['plugin:dialog|open']=()=>'/fixture/in.json';h['plugin:dialog|save']=()=>'/fixture/out.json';
          h.import_settings=()=>new Promise((resolve,reject)=>{
            window.endImport=(bad)=>{if(bad)reject('fixture: import failed');else {disk='imported';resolve(original)}}
          });
          h.export_settings=()=>{exports.push(disk)};
        """)
        settings = button(p,'Настройки').first
        settings.click(); button(p,'Импортировать настройки').click()
        p.wait_for_function("typeof endImport==='function'")
        button(p,'Установки').click(); settings.click()
        exp = button(p,'Экспортировать настройки')
        expect(exp).to_be_disabled(); exp.evaluate('el=>el.click()')
        assert p.evaluate("!exports.length && count('plugin:dialog|save')===0")
        p.evaluate("bad=>endImport(bad)",rejected)
        expect(exp).to_be_enabled()
        if rejected:
            expect(p.locator('.toast')).to_contain_text('fixture: import failed')
            assert p.evaluate("!exports.length")
        else:
            exp.click(); p.wait_for_function("exports.length===1")
            assert p.evaluate("exports")==['imported']
        p.close()


def icon_ack(browser):
    for saved in (False,True):
        p=mount(browser,"""
          window.disk={...profile('a','Profile A'),icon:'icon.png'};
          h.list_instances=()=>[structuredClone(disk)];
          h.clear_instance_icon=()=>{disk.icon=null;const snapshot=structuredClone(disk);
            return new Promise(r=>window.finishIcon=()=>r(snapshot));};
          h.update_instance=({patch})=>Object.assign(disk,patch);
        """)
        profile(p); button(p,'Сбросить').first.click(); p.wait_for_function("typeof finishIcon==='function'")
        name=p.locator('label.l',has_text='Название').locator('xpath=following-sibling::input[1]')
        name.fill('After icon change')
        if saved: p.wait_for_function("disk.name==='After icon change'")
        p.evaluate("finishIcon()"); painted(p); expect(name).to_have_value('After icon change')
        p.wait_for_function("disk.name==='After icon change'")
        p.close()


def catalog_recovery(browser):
    p=mount(browser,"""
      h.list_mc_versions=()=>count('list_mc_versions')===1?Promise.reject('catalog temporarily offline')
        :new Promise(r=>window.versionsReady=()=>r([{id:'26.2',kind:'release',releaseTime:''}]));
    """)
    button(p,'Установки').click(); button(p,'+ Новый профиль').click()
    dialog=p.get_by_role('dialog',name='Новый профиль'); expect(dialog.get_by_role('alert')).to_contain_text('catalog temporarily offline')
    expect(button(dialog,'Создать профиль')).to_be_disabled()
    button(dialog,'Повторить').click(); expect(dialog.get_by_role('status')).to_be_visible()
    p.keyboard.press('Escape'); button(p,'+ Новый профиль').click()
    assert p.evaluate("count('list_mc_versions')") == 2
    p.evaluate("versionsReady()"); expect(dialog.locator('select')).to_have_value('26.2')
    expect(button(dialog,'Создать профиль')).to_be_enabled()
    p.close()

    p=mount(browser,"""
      h.list_mc_versions=()=>[{kind:'custom',id:'local~example',releaseTime:''}];
      h.create_instance=()=>profile('new','Local world');h.update_instance=()=>{};
    """)
    button(p,'Установки').click(); button(p,'+ Новый профиль').click()
    dialog=p.get_by_role('dialog',name='Новый профиль')
    expect(dialog.locator('select')).to_have_value('local~example')
    button(dialog,'Создать профиль').click(); p.wait_for_function("count('create_instance')===1")
    assert 'local~example' in p.evaluate("Object.values(calls.find(c=>c[0]==='create_instance')[1])")
    p.close()


def titlebar_drag(browser):
    p=mount(browser,""); expect(p.locator('.tb-mid')).to_be_visible()
    expect(p.locator('#tb')).to_have_attribute('data-tauri-drag-region','deep')
    assert not p.locator('#tb button[data-tauri-drag-region]').count()
    crates=Path(os.environ.get('CARGO_HOME', Path.home()/'.cargo'))/'registry/src'
    scripts=[*crates.glob('*/tauri-2.12.4/src/window/scripts/drag.js')]
    if os.environ.get('TAURI_DRAG_JS'): scripts=[Path(os.environ['TAURI_DRAG_JS'])]
    if not scripts:
        print('NOTE: native Tauri drag handler not cached; markup and clickable boundaries checked')
    else:
        p.evaluate(scripts[0].read_text().replace('__TEMPLATE_os_name__',"'windows'"))
        x,y=p.locator('.tb-mid').evaluate('el=>{const r=el.getBoundingClientRect();return [r.left+r.width*.6,r.top+r.height/2]}')
        p.mouse.click(x,y)
        assert p.evaluate("count('plugin:window|start_dragging')") == 1
        p.mouse.dblclick(x,y)
        assert p.evaluate("count('plugin:window|internal_toggle_maximize')") >= 1
        count=p.evaluate("count('plugin:window|start_dragging')")
        button(p,'Minimize').click()
        assert p.evaluate("count('plugin:window|start_dragging')") == count
        assert p.evaluate("count('plugin:window|minimize')") == 1
    p.close()


def chinese_versions(browser):
    p=mount(browser,"""
      const inv=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const value=await inv(cmd,args);return cmd==='get_config'?{...value,lang:'zh',checkLauncherUpdates:true}:value;};
      h.check_launcher_update=()=>({current:'1.0.11',version:'1.0.12',notes:'',page:'',download:'',autoInstall:false});
    """)
    p.get_by_role('dialog').wait_for()
    line=p.locator('.mod .r > p.hint').first
    expect(line).to_contain_text('已发布')
    for v in ('1.0.12','1.0.11'): expect(line).to_contain_text(v)
    p.close()


def background_import(browser):
    for navigate in (False,True):
        p=mount(browser,"""
          h['plugin:dialog|open']=()=>'/fixture/pack.zip';
          h.import_pack=()=>new Promise(r=>window.completeImport=()=>r(profile('new','Imported pack')));
          h.update_instance=()=>{};
        """)
        button(p,'Установки').click(); button(p,'Импорт CurseForge').click()
        p.wait_for_function("typeof completeImport==='function'")
        if navigate:
            p.locator('.inst-main',has_text='Profile B').click()
            name=p.locator('label.l',has_text='Название').locator('xpath=following-sibling::input[1]')
            name.focus()
        p.evaluate('completeImport()'); painted(p)
        if navigate:
            expect(p.locator('.screen-title')).to_have_text('Profile B')
            expect(name).to_be_focused(); name.press('End'); p.keyboard.type('X')
            p.wait_for_function("count('update_instance')>0")
            assert p.evaluate("calls.filter(c=>c[0]==='update_instance').map(c=>c[1].id)")==['b']
            button(p,'Установки').click()
            expect(p.locator('.inst-card.on')).to_contain_text('Profile BX')
        else:
            expect(p.locator('.inst-card.on')).to_contain_text('Imported pack')
        expect(p.locator('.inst-main',has_text='Imported pack')).to_have_count(1)
        p.close()


def installations_retry_and_preserve_rows(browser):
    p=mount(browser,"""
      h.list_instances=()=>new Promise((resolve,reject)=>{
        (window.instanceReads||=[]).push((kind)=>kind==='error' ? reject('Directory temporarily unreadable') :
          resolve(kind==='empty'?[]:[profile('a','Confirmed profile')]));
      });
    """)
    button(p,'Установки').click()
    expect(p.get_by_role('status').filter(has_text='Загружаю установки')).to_be_visible()
    expect(p.get_by_text('Установок пока нет.')).to_have_count(0)
    p.evaluate("instanceReads[0]('error')")
    expect(p.get_by_role('alert')).to_contain_text('Directory temporarily unreadable')
    button(p,'Главная').click(); button(p,'Установки').click()
    expect(p.get_by_role('alert')).to_contain_text('Directory temporarily unreadable')
    button(p,'Повторить').click()
    p.wait_for_function("instanceReads.length===2")
    p.evaluate("instanceReads[1]('rows')")
    expect(p.locator('.inst-main',has_text='Confirmed profile')).to_be_visible()
    expect(p.get_by_role('alert')).to_have_count(0)

    # A routine game-state refresh may fail or arrive out of order.
    p.evaluate("fire('game-exit',{id:'a',code:0})")
    p.wait_for_function("instanceReads.length===3")
    p.evaluate("instanceReads[2]('error')")
    expect(p.get_by_role('alert')).to_contain_text('Directory temporarily unreadable')
    expect(p.locator('.inst-main',has_text='Confirmed profile')).to_be_visible()
    button(p,'Повторить').click();p.wait_for_function("instanceReads.length===4")
    p.evaluate("fire('game-exit',{id:'a',code:0})")
    p.wait_for_function("instanceReads.length===5")
    p.evaluate("instanceReads[4]('empty')")
    expect(p.get_by_text('Установок пока нет.')).to_be_visible()
    p.evaluate("instanceReads[3]('error')"); painted(p)
    expect(p.get_by_role('alert')).to_have_count(0)
    p.close()


def loader_versions_retry_keeps_pin_and_scope(browser):
    p=mount(browser,"""
      window.fabricReads=[];
      h.list_instances=()=>[{...profile('a','Profile A'),loader:'fabric',loaderVersion:'0.16.4'},
        {...profile('b','Profile B'),loader:'forge',loaderVersion:'51.0.2'}];
      h.list_loader_versions=({loader})=>loader==='forge'?['51.0.3','51.0.2']:
        new Promise((resolve,reject)=>fabricReads.push((ok)=>
          ok ? resolve(['0.17.1','0.16.4']) : reject('Loader service unavailable')));
    """)
    profile(p)
    p.wait_for_function('fabricReads.length===1')
    p.evaluate('fabricReads[0](false)')
    expect(p.get_by_role('alert')).to_contain_text('Loader service unavailable')
    picker=p.locator('select',has=p.locator('option[value="0.16.4"]'))
    expect(picker).to_have_value('0.16.4')
    expect(picker).to_be_disabled()
    button(p,'Повторить').click();p.wait_for_function('fabricReads.length===2')
    expect(p.get_by_role('status').filter(has_text='Загрузка версий')).to_be_visible()
    p.evaluate('fabricReads[1](true)')
    expect(picker).to_be_enabled()
    expect(picker).to_have_value('0.16.4')
    assert p.evaluate("count('update_instance')===0")
    picker.select_option('0.17.1')
    p.wait_for_function("calls.some(([cmd,a])=>cmd==='update_instance' && a.id==='a' && a.patch.loaderVersion==='0.17.1')")

    p.locator('[data-plugin-el="bottom.current"]').click()
    p.locator('.bottom-pick').get_by_text('Profile B',exact=True).click()
    expect(p.locator('option[value="51.0.3"]')).to_have_count(1)
    expect(p.locator('option[value="0.17.1"]')).to_have_count(0)
    p.close()


def screenshot_failure_is_not_empty_and_retains_gallery(browser):
    p=mount(browser,"""
      window.shotsMode='error';
      h.list_screenshots=()=>shotsMode==='error' ? Promise.reject('Screenshot folder unreadable')
        : (shotsMode==='rows'?[{file:'real-shot.png',size:128,modified:0}]:[]);
    """)
    profile(p); button(p,'Скриншоты').click()
    expect(p.get_by_role('alert')).to_contain_text('Screenshot folder unreadable')
    empty=p.get_by_text('Скриншотов пока нет. Нажмите F2 в игре.',exact=True)
    expect(empty).to_have_count(0)
    p.evaluate("shotsMode='rows'"); button(p,'Обновить').click()
    shot=p.locator('[title="real-shot.png"]')
    expect(shot).to_be_visible()
    expect(p.get_by_role('alert')).to_have_count(0)
    p.evaluate("shotsMode='error'"); button(p,'Обновить').click()
    expect(p.get_by_role('alert')).to_contain_text('Screenshot folder unreadable')
    expect(shot).to_be_visible()
    p.evaluate("shotsMode='empty'"); button(p,'Обновить').click()
    expect(empty).to_be_visible()
    expect(shot).to_have_count(0)
    p.close()


def modrinth_discovery_retries_inside_dialog(browser):
    p=mount(browser,"""
      h.list_modrinth_profiles=()=>new Promise((resolve,reject)=>{
        (window.localReads||=[]).push((kind)=>kind==='error' ? reject('Modrinth directory unreadable')
          : resolve(kind==='empty'?[]:[{name:'Existing Modrinth Profile',path:'/fixture/mr',
            loader:'fabric',mcVersion:'1.21.5',loaderVersion:'0.17.1',mods:1,needsRuntime:false,hasIcon:false}]));
      });
    """)
    button(p,'Установки').click(); button(p,'Импорт Modrinth').click()
    d=p.get_by_role('dialog',name='Импорт Modrinth')
    empty=d.get_by_text('Профили Modrinth App не найдены.',exact=True)
    expect(d.get_by_role('status')).to_be_visible()
    expect(button(d,'Выбрать .mrpack')).to_be_enabled()
    p.evaluate("localReads[0]('error')")
    expect(d.get_by_role('alert')).to_contain_text('Modrinth directory unreadable')
    expect(empty).to_have_count(0)
    expect(button(d,'Выбрать .mrpack')).to_be_enabled()
    button(d,'Повторить').click()
    expect(d.get_by_role('status')).to_be_visible()
    p.evaluate("localReads[1]('rows')")
    expect(d.get_by_role('button',name='Existing Modrinth Profile',exact=False)).to_be_visible()
    expect(d.get_by_role('alert')).to_have_count(0)

    button(d,'Закрыть').click(); button(p,'Импорт Modrinth').click()
    expect(d.get_by_role('status')).to_be_visible()
    p.evaluate("localReads[2]('empty')")
    expect(empty).to_be_visible()
    assert p.evaluate("count('import_modrinth_profile')===0 && count('import_pack')===0")
    p.close()


def disappeared_version_requires_deliberate_reselection(browser):
    p=mount(browser,"""
      window.keepOldVersion=true;
      h.list_mc_versions=()=>[{id:'1.21.5',kind:'release',releaseTime:''},
        ...(keepOldVersion?[{id:'25w15a',kind:'snapshot',releaseTime:''}]:[])];
      h.create_instance=({name,mcVersion})=>({...profile('new',name),mcVersion});
      h.update_instance=()=>{};
    """)
    button(p,'Установки').click(); button(p,'+ Новый профиль').click()
    d=p.get_by_role('dialog',name='Новый профиль')
    select=d.locator('select')
    select.select_option('25w15a')
    expect(select).to_have_value('25w15a')
    p.evaluate("keepOldVersion=false")
    button(d,'Обновить список версий').click()
    expect(d.get_by_role('alert')).to_contain_text('25w15a')
    expect(select).to_have_value('25w15a')
    expect(button(d,'Создать профиль')).to_be_disabled()
    assert p.evaluate("count('create_instance')===0")

    select.select_option('1.21.5')
    expect(d.get_by_role('alert')).to_have_count(0)
    button(d,'Создать профиль').click()
    p.wait_for_function("count('create_instance')===1")
    assert p.evaluate("calls.find(([cmd])=>cmd==='create_instance')[1].mcVersion")=='1.21.5'
    p.close()


def latest_java_scan_wins_and_errors_are_distinct(browser):
    p=mount(browser,"""
      const native=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await native(cmd,args);
        return cmd==='get_config'?{...a,onboarded:false}:a;};
      window.scanResult='readable';
      h.detect_javas=()=>{const n=count('detect_javas');
        if(n===1)return new Promise(r=>window.finishStartupScan=()=>r([]));
        if(n===2)return new Promise(r=>window.finishFindScan=()=>r([]));
        return scanResult==='readable' ?
          [{path:'/fixture/java-21/bin/java',major:21,version:'21.0.7',arch:'x86_64'}] :
          Promise.reject('Java list read failed');
      };
      h.install_java=()=>'/fixture/java-21/bin/java';
    """)
    language = p.get_by_role('button',name='Русский',exact=False)
    expect(language).to_be_visible()
    assert p.evaluate("count('detect_javas')===0")
    language.click()
    expect(p.get_by_role('status').filter(has_text='Ищу Java')).to_be_visible()
    empty=p.get_by_text('Java пока не найдена',exact=False)
    expect(empty).to_have_count(0)
    button(p,'Найти автоматически').click()
    p.wait_for_function("typeof finishFindScan==='function'")
    button(p,'Java 21').click()
    found=p.get_by_text('/fixture/java-21/bin/java',exact=True)
    expect(found).to_be_visible()
    p.evaluate("finishFindScan();finishStartupScan()"); painted(p)
    expect(found).to_be_visible()
    expect(empty).to_have_count(0)
    p.evaluate("scanResult='error'");button(p,'Найти автоматически').click()
    expect(p.get_by_role('alert')).to_contain_text('Java list read failed')
    expect(found).to_be_visible()
    expect(empty).to_have_count(0)
    p.evaluate("scanResult='readable'");button(p,'Найти автоматически').click()
    expect(p.get_by_role('alert')).to_have_count(0)
    expect(found).to_be_visible()
    assert p.evaluate("count('install_java')===1")
    p.close()


if __name__=='__main__':
    with sync_playwright() as pw:
        browser=pw.chromium.launch(executable_path=os.environ.get('FRONTEND_CHROMIUM'),args=['--no-sandbox'])
        for test in (same_loader, settings_io, icon_ack, catalog_recovery, titlebar_drag, chinese_versions, background_import,
                     installations_retry_and_preserve_rows, loader_versions_retry_keeps_pin_and_scope,
                     screenshot_failure_is_not_empty_and_retains_gallery, modrinth_discovery_retries_inside_dialog,
                     disappeared_version_requires_deliberate_reselection, latest_java_scan_wins_and_errors_are_distinct):
            test(browser)
            print('PASS',test.__name__,flush=True)
        browser.close()
