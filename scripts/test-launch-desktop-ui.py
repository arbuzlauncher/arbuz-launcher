"""Offline desktop/launch UI regressions against the production bundle.

Run pnpm build first. All provider, game, and native window requests are mocked.
Use FRONTEND_CHROMIUM to point at a local Chromium executable.
"""
import os
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

f = runpy.run_path(str(Path(__file__).with_name('test-profile-workflows.py')))
mount, profile, tab, painted = [f[k] for k in ('mount', 'profile', 'tab', 'painted')]


def btn(scope, name):
    return scope.get_by_role('button', name=name, exact=True)


def launch_controls():
    return """
    window.active={}; window.cancelCalls=[];
    const fixtureInvoke=__TAURI_INTERNALS__.invoke;
    __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await fixtureInvoke(cmd,args);return cmd==='get_config'?{...a,showConsole:true}:a;};
    h.launch_instance=({id,session})=>new Promise(resolve=>{ active[id]={resolve,session}; });
    h.stop_instance=({id})=>{cancelCalls.push(id);};
    window.stage=(id,pct)=>fire('progress',{id,pct});
    window.ready=id=>fire('launch-ready',{id,session:active[id].session});
    window.begin=id=>{fire('game-start',{id,session:active[id].session}); stage(id,100);};
    window.finish=(id,code=0)=>{fire('game-exit',{id,code,session:active[id].session}); active[id].resolve(); delete active[id];};
    window.emitLine=(id,line)=>fire('game-log',{id,line,session:active[id].session});
    h.game_monitor=()=>({found:true,ramMb:1024,cpuPct:10});
    Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{window.copied=text;}}});
    """


def card(p, id):
    return p.locator('.inst-card', has_text='Profile '+id.upper())


def start_from_card(p, id):
    btn(card(p,id), 'Играть').click()
    p.wait_for_function('id=>Boolean(active[id])',arg=id)


def launch_feedback(browser):
    p=mount(browser,launch_controls())
    profile(p); tab(p,'Консоль')
    play=p.locator('.bottom-play')
    play.click(); p.wait_for_function("Boolean(active.a)")
    p.evaluate("stage('a',46); stage('b',31); stage('a',27)")
    expect(play).to_have_text('Стоп')
    expect(p.locator('.con-state')).to_have_text('Загрузка библиотек… 46%')
    expect(p.locator('.bottom-mid').get_by_role('progressbar')).to_have_attribute('aria-valuenow','46')
    btn(p,'Установки').click()
    expect(card(p,'a').get_by_role('progressbar')).to_have_attribute('aria-valuenow','46')
    expect(card(p,'b').get_by_role('progressbar')).to_have_count(0)
    btn(card(p,'a'), 'Стоп').click()
    expect(play).to_be_disabled()
    expect(card(p,'a').get_by_role('status')).to_have_text('Останавливаю…')
    assert p.evaluate("cancelCalls.length") == 0
    p.evaluate("ready('a'); ready('a')")
    p.wait_for_function("cancelCalls.length===1")
    assert p.evaluate("cancelCalls")==['a']
    p.evaluate("finish('a')")
    expect(play).to_be_enabled()
    expect(play).to_have_text('ИГРАТЬ')
    assert p.evaluate("cancelCalls")==['a']
    p.close()

    p=mount(browser, launch_controls()+"""
      h.stop_instance=({id})=>Promise.reject('Fixture stop unavailable');
      const fixture=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async (cmd,args)=>{
        const value=await fixture(cmd,args);return cmd==='get_config'?{...value,showConsole:false}:value;
      };
    """)
    play=p.locator('.bottom-play')
    play.click(); p.wait_for_function("Boolean(active.a)")
    p.evaluate("ready('a'); begin('a')")
    expect(play).to_have_text('Стоп'); play.click()
    expect(p.locator('.toast')).to_contain_text('Fixture stop unavailable')
    expect(play).to_be_enabled()
    assert p.evaluate("count('stop_instance')")==1
    p.close()


def hide_releases_last_owner(browser):
    visibility="""
      const previousInvoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await previousInvoke(cmd,args);return cmd==='get_config'?{...a,closeOnLaunch:true,showConsole:false}:a;};
      window.visibility=[]; window.shown=true;
      h['plugin:window|is_visible']=()=>shown;
      h['plugin:window|hide']=()=>{visibility.push('hide'); shown=false;};
      h['plugin:window|show']=()=>{visibility.push('show'); shown=true;};
    """
    for first,last in (('a','b'),('b','a')):
        p=mount(browser, launch_controls()+visibility)
        btn(p,'Установки').click()
        start_from_card(p,'a');start_from_card(p,'b')
        p.evaluate("ready('a'); ready('b'); begin('a'); begin('b')")
        p.wait_for_function("visibility.length===1")
        if first == 'b':
            # Toggle change cannot renounce a lease that already hid the window.
            btn(p.locator('#sb'),'Настройки').click()
            p.get_by_role('switch',name='Скрывать лаунчер при запуске игры').click()
            p.wait_for_function("calls.some(([cmd,a])=>cmd==='set_config' && a.cfg.closeOnLaunch===false)")
        p.evaluate("id=>finish(id)",first)
        p.wait_for_function("count('list_instances')>=2")
        painted(p)
        assert p.evaluate("visibility")==['hide']
        assert p.evaluate("count('plugin:window|set_focus')")==0
        assert p.evaluate("id=>Boolean(active[id])",last)
        p.evaluate("id=>finish(id)",last)
        p.wait_for_function("count('plugin:window|set_focus')===1")
        assert p.evaluate("visibility")==['hide','show']
        p.close()
    # Never restore a window that was already hidden. Nor raise one the user
    # already restored through the tray while Minecraft was running.
    for originally_shown in (False,True):
        p=mount(browser,launch_controls()+visibility)
        p.evaluate("shown=>window.shown=shown",originally_shown)
        btn(p,'Установки').click()
        start_from_card(p,'a')
        p.evaluate("ready('a'); begin('a')")
        p.wait_for_function("count('plugin:window|is_visible')===1")
        if originally_shown:
            p.wait_for_function("visibility.length===1")
            p.evaluate("shown=true")
        p.evaluate("finish('a')")
        p.wait_for_function("count('list_instances')>=2")
        painted(p)
        assert p.evaluate("visibility")==(['hide'] if originally_shown else [])
        assert p.evaluate("count('plugin:window|set_focus')")==0
        p.close()


def directory_preserves_edits(browser):
    p=mount(browser,"""
      window.disk={...profile('a','Profile A'),gameDir:null};
      h.list_instances=()=>[structuredClone(disk),profile('b','Profile B')];
      h['plugin:dialog|open']=()=>'/fixture/external';
      h.set_instance_game_dir=({path})=>{disk.gameDir=path;const snapshot=structuredClone(disk);
        return new Promise(r=>window.finishDir=()=>r(snapshot));};
      h.update_instance=({patch})=>Object.assign(disk,patch);
    """)
    profile(p)
    choose=btn(p,'Выбрать папку')
    choose.click()
    p.wait_for_function("typeof finishDir==='function'")
    expect(choose).to_be_disabled()
    name=p.locator('label.l',has_text='Название').locator('xpath=following-sibling::input[1]')
    name.fill('Keeps acknowledged name')
    p.wait_for_function("disk.name==='Keeps acknowledged name'"); painted(p)
    p.evaluate("finishDir()")
    expect(p.get_by_text('/fixture/external',exact=True)).to_be_visible()
    expect(name).to_have_value('Keeps acknowledged name')
    assert p.evaluate("disk.name")== 'Keeps acknowledged name'
    reset=btn(p,'Вернуть папку профиля')
    reset.click()
    expect(choose).to_be_disabled()
    expect(reset).to_be_disabled()
    p.wait_for_function("count('set_instance_game_dir')===2")
    name.fill('Keeps pending name')
    p.evaluate("finishDir()")
    expect(p.get_by_text('/fixture/external',exact=True)).to_have_count(0)
    expect(reset).to_have_count(0)
    expect(name).to_have_value('Keeps pending name')
    expect(p.locator('.bottom-cur')).to_contain_text('Keeps pending name')
    p.wait_for_function("disk.name==='Keeps pending name'")
    p.close()


def recovered_catalog_local_only(browser):
    p=mount(browser,"""
      window.connected=false;
      h.list_mc_versions=()=>[{kind:'custom',id:'local~example',releaseTime:''},
        ...(connected?[{id:'26.2',kind:'release',releaseTime:''}]:[])];
      h.create_instance=({name,mcVersion})=>({...profile('new',name),mcVersion});
    """)
    btn(p,'Установки').click();btn(p,'+ Новый профиль').click()
    d=p.get_by_role('dialog',name='Новый профиль')
    expect(d.locator('select')).to_have_value('local~example')
    expect(btn(d,'Создать профиль')).to_be_enabled()
    expect(btn(d,'Последняя версия')).to_be_disabled()
    p.evaluate("connected=true")
    p.keyboard.press('Escape');btn(p,'+ Новый профиль').click()
    btn(d,'Повторить').click()
    expect(btn(d,'Последняя версия 26.2')).to_be_enabled()
    expect(d.locator('select')).to_have_value('local~example')
    assert p.evaluate("count('list_mc_versions')")==2
    btn(d,'Создать профиль').click()
    p.wait_for_function("calls.some(([cmd,a])=>cmd==='create_instance' && a.mcVersion==='local~example')")
    p.close()


def console_separates_sessions(browser):
    p=mount(browser,launch_controls() + "h.read_game_log=()=>['stale latest.log'];")
    play=p.locator('.bottom-play')
    play.click(); p.wait_for_function("Boolean(active.a)")
    p.evaluate("window.old=active.a.session; ready('a'); begin('a'); emitLine('a','[ERROR] yesterday old crash text')")
    overlay=p.locator('.mod.wide')
    expect(overlay.get_by_text('ошибок: 1',exact=True)).to_be_visible()
    p.evaluate("finish('a')");expect(play).to_have_text('ИГРАТЬ')
    play.click(); p.wait_for_function("Boolean(active.a) && old!==active.a.session")
    p.evaluate("""ready('a'); emitLine('a','[INFO] early line'); begin('a');
      emitLine('a','[INFO] second session healthy');
      fire('game-log',{id:'a',session:old,line:'[ERROR] late old error'});
      fire('game-exit',{id:'a',session:old,code:1});
    """)
    expect(overlay.get_by_text('[INFO] early line',exact=True)).to_be_visible()
    expect(overlay.get_by_text('[INFO] second session healthy',exact=True)).to_be_visible()
    expect(overlay.get_by_text('в реальном времени',exact=True)).to_be_visible()
    expect(overlay.get_by_text('ошибок:',exact=False)).to_have_count(0)
    expect(overlay.get_by_text('old',exact=False)).to_have_count(0)
    expect(overlay.get_by_text('stale latest.log',exact=False)).to_have_count(0)
    btn(overlay,'Закрыть').click()
    profile(p); tab(p,'Консоль')
    expect(p.locator('.con-body')).not_to_contain_text('old')
    btn(p,'Копировать лог прошлого запуска').click()
    p.wait_for_function("window.copied==='[ERROR] yesterday old crash text'")
    p.close()


def console_batches_bursts_without_losing_the_tail_or_replaying_cleared_lines(browser):
    p = mount(browser, launch_controls())
    profile(p)
    tab(p, 'Консоль')
    p.locator('.bottom-play').click()
    p.wait_for_function("Boolean(active.a)")
    p.evaluate("""() => {
        ready('a');
        for (let i = 0; i < 2501; i++) emitLine('a', 'Burst ' + i);
    }""")
    console = p.locator('.con-panel')
    expect(console.locator('.con-body').get_by_text('Burst 2500', exact=True)).to_be_visible()
    btn(console, 'Копировать').click()
    assert p.evaluate("copied.split('\\n').length===2000 && copied.startsWith('Burst 501\\n')")

    p.evaluate("""() => {
        emitLine('a', 'Queued before clear');
        [...document.querySelectorAll('.con-panel button')].find(b => b.textContent.trim() === 'Очистить').click();
        emitLine('a', 'After clear');
        finish('a');
    }""")
    expect(console.locator('.con-body .con-line')).to_have_count(1)
    expect(console.locator('.con-body .con-line')).to_have_text('After clear')
    p.close()


def console_recognizes_log_format(browser):
    p=mount(browser,launch_controls())
    p.locator('.bottom-play').click();p.wait_for_function("Boolean(active.a)")
    p.evaluate("""ready('a'); begin('a');
      emitLine('a','[18:01:07] [Render thread/ERROR]: vanilla fixture error');
      emitLine('a','[18:01:08] [Render thread/WARN]: vanilla fixture warning');
      emitLine('a','[ERROR] alternate prefix passes');
      emitLine('a','[INFO] ordinary body contains [ERROR]');
      emitLine('a','    at example.Fixture.method(Fixture.java:1)');
    """)
    d=p.locator('.mod.wide')
    expect(d.get_by_text('ошибок: 3',exact=True)).to_be_visible()
    expect(d.get_by_text('предупреждений: 1',exact=True)).to_be_visible()
    btn(d,'Ошибки').click()
    expect(d.get_by_text('[ERROR] alternate prefix passes',exact=True)).to_be_visible()
    expect(d.get_by_text('vanilla fixture error')).to_be_visible()
    expect(d.get_by_text('ordinary body')).to_have_count(0)
    btn(d,'Предупр.').click()
    expect(d.get_by_text('vanilla fixture warning')).to_be_visible()
    btn(d,'Копировать всё').click()
    p.wait_for_function("window.copied==='[18:01:08] [Render thread/WARN]: vanilla fixture warning'")
    p.close()


def live_blocks_survive_rollover_and_copy_the_pending_filtered_tail(browser):
    p = mount(browser, launch_controls())
    d = active_console(p)
    p.evaluate("""() => {
        window.batch = lines => fire('game-log', {id:'a', session:active.a.session, lines});
        for (let first = 0; first < 2000; first += 100) {
            batch(Array.from({length:100}, (_, i) => {
                const n = first + i;
                return (n % 100 === 0 ? '[ERROR]' : '[INFO]') + ' line ' + n;
            }));
        }
    }""")
    rows = d.locator('.con-line')
    expect(rows).to_have_count(2000)
    expect(d.get_by_text('ошибок: 20', exact=True)).to_be_visible()
    p.evaluate("""() => {
        const rows = document.querySelectorAll('.game-console .con-line');
        window.keptRow = rows[900];
        window.keptFirst = rows[75];
        batch(Array.from({length:75}, (_, i) => '[INFO] new ' + i));
        fire('game-log', {id:'a', session:active.a.session - 1, lines:['[ERROR] stale batch']});
    }""")
    expect(rows.last).to_have_text('[INFO] new 74')
    expect(rows.first).to_have_text('[INFO] line 75')
    expect(d.get_by_text('ошибок: 19', exact=True)).to_be_visible()
    assert p.evaluate("keptRow.isConnected && keptRow.textContent === '[ERROR] line 900'")
    assert p.evaluate("keptFirst === document.querySelector('.game-console .con-line')")
    btn(d, 'Ошибки').click()
    d.get_by_role('textbox', name='Поиск по логу').fill('LINE 9')
    expect(rows).to_have_count(1)
    p.evaluate("""() => {
        batch(['[ERROR] line 9000', '[WARN] line 9001', '[ERROR] unrelated']);
        [...document.querySelectorAll('.game-console button')].find(
            b => b.textContent.trim() === 'Копировать всё').click();
    }""")
    assert p.evaluate("copied") == "[ERROR] line 900\n[ERROR] line 9000"
    expect(rows).to_have_count(2)
    p.close()


def menu_dismisses_escape_and_blur(browser):
    p=mount(browser,'')
    btn(p,'Установки').click()
    more=p.locator('#inst-more-a')
    more.focus();more.press('Enter')
    menu=p.locator('.inst-menu')
    expect(menu).to_be_visible()
    expect(more).to_have_attribute('aria-expanded','true')
    p.keyboard.press('Escape')
    expect(menu).to_have_count(0)
    expect(more).to_be_focused()
    more.press('Enter');p.keyboard.press('Tab')
    expect(btn(menu,'Настройки')).to_be_focused()
    p.keyboard.press('Escape')
    expect(more).to_be_focused()
    expect(more).to_have_attribute('aria-expanded','false')
    more.press('Enter')
    for _ in range(5): p.keyboard.press('Tab')
    expect(card(p,'b').locator('.inst-main')).to_be_focused()
    expect(menu).to_have_count(0)
    expect(p.locator('.menu-backdrop')).to_have_count(0)
    p.close()


def large_installation_list_preserves_progress_and_offscreen_controls(browser):
    p = mount(browser, launch_controls() + """
      h.list_instances = () => Array.from({length:100}, (_, i) =>
        ({...profile(i ? 'p'+i : 'a', i ? 'Profile '+i : 'Profile A'), iconPreset:'grass'}));
    """)
    btn(p, 'Установки').click()
    expect(p.locator('.inst-card')).to_have_count(100)
    start_from_card(p, 'a')
    p.evaluate("stage('a',32)")
    expect(card(p, 'a').get_by_role('progressbar')).to_have_attribute('aria-valuenow','32')
    last = p.locator('#inst-more-p99')
    last.scroll_into_view_if_needed()
    last.click()
    menu = p.locator('#inst-menu-p99')
    expect(menu).to_be_visible()
    p.evaluate("stage('a',68)")
    expect(card(p, 'a').get_by_role('progressbar')).to_have_attribute('aria-valuenow','68')
    expect(p.locator('.inst-card [role=progressbar]')).to_have_count(1)
    expect(last).to_have_attribute('aria-expanded','true')
    btn(menu, 'Открыть папку').click()
    p.wait_for_function("calls.some(([n,a])=>n==='open_instance_folder' && a.id==='p99')")
    expect(menu).to_have_count(0)
    expect(p.locator('.menu-backdrop')).to_have_count(0)
    p.close()


def active_console(p):
    p.locator('.bottom-play').click()
    p.wait_for_function("Boolean(active.a)")
    p.evaluate("ready('a'); begin('a')")
    d = p.locator('.mod.game-console')
    expect(d).to_be_visible()
    return d


def auto_console_focus_keeps_stop_in_background(browser):
    p = mount(browser, launch_controls())
    d = active_console(p)
    expect(d).to_have_role('dialog')
    expect(d).to_have_accessible_name('Консоль игры')
    expect(d.get_by_role('textbox', name='Поиск по логу')).to_be_focused()
    p.keyboard.press('Enter')
    assert p.evaluate("count('stop_instance')") == 0
    d.get_by_role('button', name='Копировать всё').focus()
    p.keyboard.press('Tab')
    expect(d.get_by_role('button', name='Закрыть', exact=True)).to_be_focused()
    p.keyboard.press('Shift+Tab')
    expect(d.get_by_role('button', name='Копировать всё')).to_be_focused()
    p.keyboard.press('Escape')
    expect(d).to_have_count(0)
    expect(p.locator('.bottom-play')).to_be_focused()
    p.keyboard.press('Enter')
    p.wait_for_function("count('stop_instance')===1")
    assert p.evaluate("cancelCalls") == ['a']
    p.close()


def stack_frames_pass_binary_class_to_ipc(browser):
    p = mount(browser, launch_controls() + """
        h.find_class_owner=({class:cls})=>({name:'Owner '+cls,file:'fixture.jar'});
    """)
    d = active_console(p)
    p.evaluate("""() => {
      for (const [prefix,frame] of [
        ['', 'com.example.FixtureMod.trigger(FixtureMod.java:17)'],
        ['app//','com.example.FixtureMod$Helper.<init>(FixtureMod.java:5)'],
        ['minecraft@1.2/','Plain.run(Plain.java:10)'],
      ]) emitLine('a', '    at '+prefix+frame);
    }""")
    for idx, cls in enumerate(['com.example.FixtureMod','com.example.FixtureMod$Helper','Plain']):
        d.locator('.con-frame').nth(idx).click()
        expect(d.get_by_text('Owner '+cls+' (fixture.jar)',exact=False)).to_be_visible()
        assert p.evaluate("calls.filter(([cmd])=>cmd==='find_class_owner').at(-1)[1]") == {'id':'a','class':cls}
    p.close()


def late_stack_lookup_cannot_replace_or_reopen_selection(browser):
    p = mount(browser, launch_controls() + """
        h.find_class_owner=({class:cls})=>new Promise((resolve,reject)=>{
          (window.lookup ||= {})[cls] = {resolve,reject};
        });
    """)
    d = active_console(p)
    p.evaluate("""emitLine('a','    at example.First.call(First.java:1)');
    emitLine('a','    at example.Second.call(Second.java:2)');""")
    first = d.locator('.con-frame', has_text='example.First')
    second = d.locator('.con-frame', has_text='example.Second')
    first.click(); second.click()
    p.wait_for_function("Boolean(window.lookup?.['example.Second'])")
    p.evaluate("lookup['example.Second'].resolve({name:'Second selection',file:'second.jar'})")
    expect(d.get_by_text('Second selection',exact=False)).to_be_visible()
    p.evaluate("lookup['example.First'].resolve({name:'First obsolete selection',file:'first.jar'})")
    painted(p)
    expect(d.get_by_text('First obsolete selection',exact=False)).to_have_count(0)
    expect(d.get_by_text('Second selection',exact=False)).to_be_visible()
    # A rejected old request is equally obsolete.
    first.click(); second.click()
    p.wait_for_function("count('find_class_owner')===4")
    p.evaluate("lookup['example.First'].reject('old lookup rejected')")
    painted(p)
    expect(d.get_by_text('old lookup rejected',exact=False)).to_have_count(0)
    expect(d.get_by_text('Ищу, какому модулю',exact=False)).to_be_visible()
    d.get_by_role('button',name='Закрыть сведения о классе',exact=True).click()
    expect(d.get_by_text('Ищу, какому модулю',exact=False)).to_have_count(0)
    p.evaluate("lookup['example.Second'].resolve({name:'Do not reopen',file:'second.jar'})")
    painted(p)
    expect(d.get_by_text('Do not reopen',exact=False)).to_have_count(0)
    expect(d).to_be_visible()
    p.close()


def quick_profile_picker_focus_and_escape(browser):
    p = mount(browser, '')
    chooser = p.locator('.bottom-cur')
    chooser.focus(); p.keyboard.press('Enter')
    expect(chooser).to_have_attribute('aria-expanded','true')
    popup = p.get_by_role('group',name='Версия для игры')
    expect(popup).to_be_visible()
    p.keyboard.press('Escape')
    expect(chooser).to_have_attribute('aria-expanded','false')
    expect(popup).to_have_count(0)
    expect(chooser).to_be_focused()
    chooser.press('Enter')
    p.keyboard.press('Tab')
    expect(popup.get_by_text('Profile A',exact=True).locator('..')).to_be_focused()
    p.keyboard.press('Tab')
    p.keyboard.press('Enter')
    expect(chooser).to_be_focused()
    expect(chooser).to_contain_text('Profile B')
    expect(popup).to_have_count(0)
    chooser.press('Enter')
    for _ in range(4): p.keyboard.press('Tab')
    expect(p.locator('.bottom-play')).to_be_focused()
    expect(popup).to_have_count(0)
    expect(p.locator('.menu-backdrop')).to_have_count(0)
    p.close()


def console_actions_fit_minimum_width_in_both_languages(browser):
    for lang, last_text in [('de','Alles kopieren'),('ru','Копировать всё')]:
        p = mount(browser, launch_controls() + f"""
          const nextInvoke=__TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke=async(cmd,args)=>{{
            const value=await nextInvoke(cmd,args);
            return cmd==='get_config'?{{...value,lang:'{lang}'}}:value;
          }};
        """)
        p.set_viewport_size({'width':960,'height':600})
        d = active_console(p)
        toolbar = d.locator('.con-tools')
        expect(toolbar.get_by_role('button',name=last_text,exact=True)).to_be_visible()
        sizes = toolbar.evaluate("""el=>{
          const panel=el.closest('.r'), outer=el.closest('.mod').getBoundingClientRect();
          return {client:el.clientWidth,scroll:el.scrollWidth,panel:panel.clientWidth,pscroll:panel.scrollWidth,
            actions:[...el.querySelectorAll('button,input')].every(c=>{
              const rect=c.getBoundingClientRect();
              return rect.left>=outer.left-1 && rect.right<=outer.right+1 && rect.bottom<=outer.bottom+1;
            })};
        }""")
        assert sizes['scroll'] <= sizes['client']+1 and sizes['pscroll'] <= sizes['panel']+1 and sizes['actions'], sizes
        p.close()


def log_refresh_selects_the_file_and_retains_stdout(browser):
    p = mount(browser, launch_controls() + """
        const nextInvoke=__TAURI_INTERNALS__.invoke;
        __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const a=await nextInvoke(cmd,args);
          return cmd==='get_config'?{...a,showConsole:false}:a;};
        h.read_game_log=()=>['file-only final diagnostic'];
    """)
    profile(p); tab(p,'Консоль')
    play = p.locator('.bottom-play')
    play.click(); p.wait_for_function("Boolean(active.a)")
    p.evaluate("ready('a'); begin('a'); emitLine('a','[INFO] stdout'); finish('a')")
    expect(play).to_have_text('ИГРАТЬ')
    expect(p.locator('.con-body')).to_contain_text('[INFO] stdout')
    refresh = p.get_by_role('button',name='Обновить',exact=True)
    refresh.click()
    expect(p.locator('.con-state')).to_have_text('из latest.log')
    expect(p.locator('.con-body')).to_contain_text('file-only final diagnostic')
    p.get_by_role('button',name='Копировать',exact=True).click()
    p.wait_for_function("window.copied==='file-only final diagnostic'")
    p.evaluate("() => {h.read_game_log=()=>Promise.reject('Fixture read failure');}")
    refresh.click()
    expect(p.locator('.toast')).to_contain_text('Fixture read failure')
    expect(p.locator('.con-body')).to_contain_text('file-only final diagnostic')
    p.get_by_role('button',name='Показать вывод процесса',exact=True).click()
    expect(p.locator('.con-body')).to_contain_text('[INFO] stdout')
    # A manual read still in flight cannot overwrite a new launch.
    p.evaluate("() => {h.read_game_log=()=>new Promise(r=>window.finishFile=r);}")
    refresh.click(); p.wait_for_function("typeof finishFile==='function'")
    play.click(); p.wait_for_function("Boolean(active.a)")
    p.evaluate("ready('a'); begin('a'); emitLine('a','[INFO] new launch'); finishFile(['Stale file'])")
    expect(p.locator('.con-body')).to_contain_text('[INFO] new launch')
    expect(p.locator('.con-body')).not_to_contain_text('Stale file')
    p.get_by_role('button',name='Копировать лог прошлого запуска',exact=True).click()
    p.wait_for_function("window.copied==='[INFO] stdout'")
    p.close()


def monitor_distinguishes_unavailable_from_stopped(browser):
    p = mount(browser, launch_controls() + """
      h.game_monitor=()=>new Promise(r=>(window.monitors ||= []).push(r));
    """)
    d = active_console(p)
    expect(d.get_by_text('в реальном времени', exact=True)).to_be_visible()
    p.wait_for_function("window.monitors?.length===1")
    expect(d.get_by_text('Получаю данные процесса…',exact=True)).to_be_visible()
    expect(d.get_by_text('Процесс завершён',exact=True)).to_have_count(0)
    p.evaluate("monitors[0]({found:false,ramMb:0,cpuPct:0})")
    expect(d.get_by_text('Данные процесса недоступны',exact=True)).to_be_visible()
    p.wait_for_function("window.monitors?.length===2")
    p.evaluate("monitors[1]({found:true,ramMb:1024,cpuPct:3})")
    expect(d.get_by_text('1.0 ГБ · CPU 3%',exact=True)).to_be_visible()
    expect(p.locator('.bottom-monitor')).to_contain_text('1.0 ГБ')
    assert p.evaluate("Boolean(active.a) && monitors.length===2")
    p.evaluate("finish('a')")
    expect(d).to_have_count(0)
    expect(p.locator('.bottom-play')).to_have_text('ИГРАТЬ')
    p.close()


def monitor_pauses_while_hidden_and_resumes_once_per_session(browser):
    p = mount(browser, launch_controls() + """
      window.monitors = [];
      window.visibility = hidden => {
        Object.defineProperty(document, 'hidden', {configurable:true, value:hidden});
        document.dispatchEvent(new Event('visibilitychange'));
      };
      h.game_monitor = () => new Promise(resolve => monitors.push(resolve));
    """)
    d = active_console(p)
    p.wait_for_function("monitors.length === 1")
    p.evaluate("visibility(true); monitors[0]({found:true,ramMb:1024,cpuPct:4})")
    p.wait_for_timeout(2200)
    assert p.evaluate("monitors.length") == 1
    p.evaluate("visibility(false); visibility(true); visibility(false)")
    p.wait_for_function("monitors.length === 2")
    p.evaluate("monitors[1]({found:true,ramMb:2048,cpuPct:5})")
    expect(d.get_by_text('2.0 ГБ · CPU 5%', exact=True)).to_be_visible()
    expect(p.locator('.bottom-monitor')).to_contain_text('2.0 ГБ')
    p.evaluate("visibility(true); finish('a')")
    expect(d).to_have_count(0)
    p.evaluate("visibility(false)")
    assert p.evaluate("monitors.length") == 2
    p.close()


if __name__=='__main__':
    with sync_playwright() as pw:
        browser=pw.chromium.launch(executable_path=os.environ.get('FRONTEND_CHROMIUM'))
        for test in (launch_feedback,hide_releases_last_owner,directory_preserves_edits,recovered_catalog_local_only,
                     console_separates_sessions, console_batches_bursts_without_losing_the_tail_or_replaying_cleared_lines,
                     console_recognizes_log_format, live_blocks_survive_rollover_and_copy_the_pending_filtered_tail,
                     menu_dismisses_escape_and_blur, large_installation_list_preserves_progress_and_offscreen_controls,
                     auto_console_focus_keeps_stop_in_background, stack_frames_pass_binary_class_to_ipc,
                     late_stack_lookup_cannot_replace_or_reopen_selection, quick_profile_picker_focus_and_escape,
                     console_actions_fit_minimum_width_in_both_languages, log_refresh_selects_the_file_and_retains_stdout,
                     monitor_distinguishes_unavailable_from_stopped,
                     monitor_pauses_while_hidden_and_resumes_once_per_session):
            test(browser)
            print('PASS',test.__name__,flush=True)
        browser.close()
