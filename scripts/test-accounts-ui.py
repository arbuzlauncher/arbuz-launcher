"""Offline production-frontend regressions for Accounts. Build first (npm run build).
All requests terminate in the existing in-memory IPC fixture, including logins.
"""
import os
import runpy
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

harness = runpy.run_path(str(Path(__file__).with_name("test-frontend-ipc.py")))

def round_two(fresh):
    common = """
      h.account_status=()=>'ok';
      const user=id=>({id,name:id,kind:'offline'});
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const r=await invoke(cmd,args);
        return cmd==='get_config'?{...r,activeAccount:chosen}:r};
    """
    def open_accounts(page):
        page.get_by_role("button", name="Аккаунты", exact=True).click()
    def card(page, name):
        return page.locator(".acc-card", has_text=name)

    page = fresh(common + """
      window.chosen=null; const users=[];h.list_accounts=()=>users.slice();
      h.ely_login=()=>new Promise(r=>window.finish=()=>{const a={id:'Saved',name:'Saved',kind:'elyby'};
        users.push(a);r(a)});
      h.set_active_account=({id})=>{chosen=id};
    """)
    open_accounts(page)
    page.get_by_role("button", name="+ Ely.by", exact=True).click()
    modal = page.locator(".mod")
    modal.locator("input[type=text]").fill("fixture")
    modal.locator("input[type=password]").fill("fixture")
    modal.get_by_role("button", name="Войти", exact=True).click()
    page.wait_for_function("typeof finish==='function'")
    modal.get_by_role("button", name="Закрыть", exact=True).click()
    page.evaluate("finish()")
    pick = card(page, "Saved").get_by_role("button", name="Использовать", exact=True)
    pick.wait_for()
    assert page.evaluate("chosen===null && count('set_active_account')===0")
    pick.click()
    card(page, "Saved").get_by_role("button", name="Активный", exact=True).wait_for()
    assert page.evaluate("chosen==='Saved' && count('set_active_account')===1")
    print("PASS first saved but unselected account remains selectable")
    page.close()

    for failed in (True, False):
        page = fresh(common + "const fail=" + str(failed).lower() + ";" + """
          window.chosen='Original';h.list_accounts=()=>['Original','Alpha','Beta'].map(user);
          h.set_active_account=({id})=>id==='Alpha'
              ? new Promise(r=>window.finishA=()=>{chosen=id;r(null)})
              : new Promise((ok,no)=>window.finishB=()=>{if(fail)no('Fixture error');else{chosen=id;ok(null)}});
        """)
        open_accounts(page)
        card(page, "Alpha").get_by_role("button", name="Использовать").click()
        page.wait_for_function("typeof finishA==='function'")
        card(page, "Beta").get_by_role("button", name="Использовать").click()
        page.evaluate("finishA()")
        page.wait_for_function("typeof finishB==='function'")
        card(page, "Alpha").get_by_role("button", name="Активный").wait_for()
        assert page.evaluate("chosen") == "Alpha"
        page.evaluate("finishB()")
        if failed:
            page.locator(".toast", has_text="Fixture error").wait_for()
        actual = "Alpha" if failed else "Beta"
        card(page, actual).get_by_role("button", name="Активный").wait_for()
        assert page.evaluate("chosen") == actual
        assert page.locator(".acc-card.on").count() == 1
        print("PASS queued account selection mirrors disk after newer " + ("failure" if failed else "success"))
        page.close()

    for menu in (False, True):
        # The returned removal snapshot deliberately arrives after a new account
        # was saved and selected; the menu version removes its active account.
        page = fresh(common + """
          window.chosen='Original'; let users=['Original','RemoveMe'].map(user), hold=false;
          h.list_accounts=()=>{const snapshot=users.slice();
            if(hold){hold=false;return new Promise(r=>window.finishRemove=()=>r(snapshot));}return snapshot;};
          h.set_active_account=({id})=>{chosen=id};
          h.remove_account=({id})=>{users=users.filter(a=>a.id!==id);hold=true;
            if(chosen===id)chosen=users[0]?.id??null; return chosen;};
          h.offline_add=({name})=>{const a=user(name);users.push(a);return a;};
        """)
        open_accounts(page)
        if menu:
            page.locator("#account-menu-trigger").click()
            page.locator("#account-menu").get_by_role("button", name="Выйти", exact=True).click()
        else:
            card(page, "RemoveMe").get_by_role("button", name="Удалить", exact=True).click()
        page.get_by_role("alertdialog").get_by_role("button", name="Выйти" if menu else "Удалить", exact=True).click()
        page.wait_for_function("typeof finishRemove==='function'")
        page.get_by_role("button", name="+ Offline-аккаунт", exact=True).click()
        modal = page.locator(".mod")
        modal.locator("input").fill("AddedNew")
        modal.get_by_role("button", name="Добавить", exact=True).click()
        modal.wait_for(state="hidden")
        card(page, "AddedNew").get_by_role("button", name="Активный").wait_for()
        page.evaluate("async()=>{finishRemove();await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}")
        assert "AddedNew" in page.locator(".acc-card.on").inner_text()
        assert page.evaluate("chosen==='AddedNew' && h.list_accounts().some(v=>v.name==='AddedNew')")
        print("PASS stale removal list cannot hide a new active account: " + ("logout" if menu else "Accounts"))
        page.close()

    page = fresh("""
      window.pack={id:'alpine',name:'Alpine',colors:{bg:'#121212',pri:'#558855'},radius:8,layout:'alpine',dark:true};
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const r=await invoke(cmd,args);
        return cmd==='get_config'?{...r,experimentalThemes:true}:r;};
      h.themes_list=()=>[pack]; h.theme_load=()=>Promise.reject('Fixture theme busy');
    """)
    page.locator(".side-item", has_text="Настройки").click()
    page.get_by_role("switch", name="Движок тем").click()
    theme = page.locator(".theme-engine-card", has_text="Alpine")
    theme.click()
    page.locator(".toast", has_text="Fixture theme busy").wait_for()
    assert "on" not in theme.get_attribute("class").split()
    assert page.evaluate("count('theme_load')===1 && !document.getElementById('theme-engine-css')")
    page.evaluate("() => {h.theme_load=()=>new Promise(resolve=>window.finishOldTheme=()=>resolve({theme:pack,css:'/*OLD*/'}));}")
    page.locator(".theme-engine").get_by_role("button", name="Обновить", exact=True).click()
    page.wait_for_function("typeof finishOldTheme==='function'")
    page.evaluate("() => {h.theme_load=()=>({theme:pack,css:'#win{--fixture:2;}'});}")
    theme.click()
    page.wait_for_function("document.getElementById('theme-engine-css')?.textContent.includes('--fixture:2')")
    page.evaluate("async()=>{finishOldTheme();await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}")
    assert page.evaluate("count('theme_load')===3 && document.getElementById('theme-engine-css').textContent.includes('--fixture:2')")
    assert "on" in theme.get_attribute("class").split()
    print("PASS failed package is not active; Refresh and reapply retry; obsolete load cannot replace CSS")
    page.close()

    page = fresh("""
      h.plugin_sidebar=()=>['A','B'].map(plugin=>({id:'home',title:'Owner '+plugin,plugin,panel:'home'}));
      h.plugin_panel_render=({plugin})=>plugin==='A' && !window.renderedA
        ? new Promise(r=>window.finishOldPanel=()=>{window.renderedA=true;r({html:'<b>Old owner A</b>'})})
        : {html:'<p>Panel of '+plugin+'</p>'};
    """)
    page.locator(".side-item", has_text="Настройки").click()
    page.get_by_role("switch", name="Система плагинов").click()
    page.get_by_role("button", name="Owner A").click()
    page.wait_for_function("typeof finishOldPanel==='function'")
    page.evaluate("fire('plugin-event',{event:'ui.open_panel',payload:{plugin:'B',payload:{panel:'home'}}})")
    page.locator(".plugin-screen .screen-title", has_text="Owner B").wait_for()
    page.wait_for_function("document.querySelector('.plugin-screen iframe')?.srcdoc.includes('Panel of B')")
    page.evaluate("async()=>{finishOldPanel();await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}")
    assert "Panel of B" in page.locator(".plugin-screen iframe").get_attribute("srcdoc")
    page.get_by_role("button", name="Назад", exact=True).click()
    page.locator(".plugin-screen .screen-title", has_text="Owner A").wait_for()
    page.get_by_role("button", name="Вперёд", exact=True).click()
    page.locator(".plugin-screen .screen-title", has_text="Owner B").wait_for()
    print("PASS same sidebar id across owners: SDK open, history and delayed render stay owner-scoped")
    page.close()


def round_three(fresh):
    def settings(page):
        page.locator(".side-item", has_text="Настройки").click()
    fixtures = """
      h.plugin_sidebar=()=>owners.flatMap(plugin=>['home','detail',...(plugin==='A'?['onlyA']:[])].map(id=>({id,title:plugin+'/'+id,plugin,panel:id})));
      h.plugin_panels=()=>[{id:'home',plugin:'B',title:'Inline B'}];
      h.plugin_panel_render=({plugin,panel})=>({html:'<p>Panel '+plugin+'/'+panel+'</p>'});
      h.plugins_list=()=>[];h.plugin_sources=()=>[];
    """
    for owners in ("['A','B']", "['B','A']"):
        p=fresh("const owners="+owners+";"+fixtures); settings(p)
        p.get_by_role('switch',name='Система плагинов').click()
        p.get_by_role('button',name='B/home',exact=True).click()
        p.frame_locator('iframe').get_by_text('Panel B/home').wait_for()
        frame=next(f for f in p.frames if f!=p.main_frame)
        denied=frame.evaluate("async()=>{await arbuz.ready();return arbuz.open('onlyA')}")
        assert denied is False
        frame.evaluate("()=>{void arbuz.open('detail')}")
        p.frame_locator('iframe').get_by_text('Panel B/detail').wait_for()
        p.locator('.plugin-screen .screen-title',has_text='B/detail').wait_for()
        next(f for f in p.frames if f!=p.main_frame).evaluate("()=>{void arbuz.ready().then(()=>arbuz.close())}")
        p.locator('.plugin-screen').wait_for(state='detached')
        p.get_by_role('button',name='Inline B').click()
        p.frame_locator('iframe').get_by_text('Panel B/home').wait_for()
        next(f for f in p.frames if f!=p.main_frame).evaluate("()=>{void arbuz.ready().then(()=>arbuz.close())}")
        p.locator('.plugin-stage').wait_for(state='detached')
        p.get_by_role('button',name='Inline B').wait_for()
        print("PASS owner-scoped JS navigation and closing full/inline panels, order "+owners, flush=True)
        p.close()

    p=fresh("""
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);return cmd==='get_config'?{...v,closeOnLaunch:false}:v};
      h['plugin:dialog|open']=()=>'/fixture/settings.json';
      h.import_settings=async()=>{
        const snapshot={...await __TAURI_INTERNALS__.invoke('get_config'),closeOnLaunch:false,hideEmpty:true};
        window.durable={...snapshot};
        return new Promise(r=>window.finishImport=()=>r(snapshot));
      };
      h.set_config=({cfg,fields})=>{for(const k of fields)window.durable[k]=cfg[k]};
    """); settings(p)
    p.get_by_role('button',name='Импортировать настройки').click()
    p.wait_for_function("typeof finishImport==='function'")
    toggle=p.get_by_role('switch',name='Скрывать лаунчер при запуске игры')
    toggle.click();p.wait_for_function("durable.closeOnLaunch===true")
    # A true exit cannot acknowledge a complete save while import is outstanding.
    p.evaluate("""async()=>{fire('launcher-before-exit',43);
      await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}""")
    assert p.evaluate("!count('launcher_exit_flush_result')")
    # Place the ACK specifically between a live edit and its debounce.
    p.evaluate("""() => {document.querySelector('.accent-presets button[title="#536dfe"]').click();finishImport();}""")
    p.wait_for_function("durable.accent==='#536dfe' && durable.closeOnLaunch")
    p.wait_for_function("calls.some(c=>c[0]==='launcher_exit_flush_result' && c[1].ticket===43 && c[1].saved===true)")
    assert toggle.get_attribute('aria-checked')=='true'
    assert p.get_by_role('switch',name='Скрывать пустые профили').get_attribute('aria-checked')=='true'
    assert p.locator('.accent-meta b').inner_text()=='#536DFE'
    print('PASS import retains acknowledged and pending edits in UI and on disk, while applying other imported fields',flush=True)
    p.close()

    p=fresh("""
      window.pack={id:'season',name:'Season Demo',plugin:'season-plugin',colors:{bg:'#121212'},radius:8,layout:'season',dark:true};
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const r=await invoke(cmd,args);return cmd==='get_config'?
        {...r,experimentalThemes:true,themeEngine:true,themePack:'season',pluginsEnabled:true}:r};
      h.theme_load=()=>window.registered?{theme:pack,css:'/*LOADED_SEASON*/'}:Promise.reject('Fixture registering');
      h.themes_list=()=>window.registered?[pack]:[];h.plugin_sidebar=()=>[];h.plugin_panels=()=>[];
    """); settings(p)
    p.locator('.toast',has_text='Fixture registering').wait_for()
    p.evaluate("""()=>{window.registered=true;fire('plugin-event',{event:'theme.registered',payload:pack})}""")
    p.wait_for_function("document.getElementById('theme-engine-css')?.textContent.includes('LOADED_SEASON')")
    p.locator('.theme-engine-card',has_text='Season Demo').wait_for()
    p.evaluate("""()=>{window.registered=false;fire('plugin-event',{event:'plugins.changed',payload:{action:'reload'}})}""")
    p.wait_for_function("!document.getElementById('theme-engine-css')")
    p.locator('.theme-engine-card',has_text='Season Demo').wait_for(state='detached')
    assert p.evaluate("!document.getElementById('win').dataset.themeLayout && !count('set_config')")
    print('PASS registering/unloading a selected plugin theme updates CSS and package list without overwriting user settings',flush=True)
    p.close()

def round_four(fresh):
    for ok in (True, False):
        p = fresh("""
          window.chosen='Original';
          const users=['Original','NewSelection'].map(id=>({id,name:id,kind:'offline'}));
          h.list_accounts=()=>users.slice();
          h.set_active_account=({id})=>new Promise((res,rej)=>window.finish=ok=>{
            if(ok){chosen=id;res(null)}else{rej('Fixture disk error')}});
          const invoke=__TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);return cmd==='get_config'?{...v,activeAccount:chosen}:v}
        """)
        p.get_by_role('button', name='Аккаунты', exact=True).click()
        p.locator('.acc-card',has_text='NewSelection').get_by_role('button',name='Использовать',exact=True).click()
        p.wait_for_function("typeof finish==='function'")
        p.evaluate("""async()=>{fire('launcher-before-exit',73);
            await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}""")
        assert p.evaluate("!count('launcher_exit_flush_result') && chosen==='Original'")
        p.evaluate("ok=>finish(ok)", ok)
        p.wait_for_function("calls.some(c=>c[0]==='launcher_exit_flush_result'&&c[1].ticket===73)")
        ack=p.evaluate("calls.filter(c=>c[0]==='launcher_exit_flush_result').at(-1)[1]")
        assert ack['saved'] == ok and p.evaluate('chosen') == ('NewSelection' if ok else 'Original')
        print('PASS native exit waits for account selection and reports its '+('success' if ok else 'failure'), flush=True)
        p.close()

    p=fresh("""
      window.users=[{id:'one',name:'ExistingUser',kind:'offline'}]; window.online=false;
      h.list_accounts=()=>online?users:Promise.reject('Fixture read failure');
      const invoke=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);
        return cmd==='get_config'?{...v,activeAccount:'one'}:v};
    """)
    p.get_by_role('button',name='Аккаунты',exact=True).click()
    alert=p.get_by_role('alert').filter(has_text='Fixture read failure'); alert.wait_for()
    assert p.get_by_text('Аккаунтов пока нет',exact=True).count()==0
    p.evaluate('window.online=true')
    alert.get_by_role('button',name='Повторить').click()
    p.locator('.acc-card.on',has_text='ExistingUser').wait_for()
    assert not alert.count() and p.evaluate("count('list_accounts')")>=2
    print('PASS account read failure is explicit; retry recovers an existing selected account',flush=True)
    p.close()

    p=fresh("""
      window.rev=1;
      const theme=()=>({id:'mint',name:'Mint '+rev,colors:{bg:'#121212'},radius:8,layout:'mint',dark:true});
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const r=await invoke(cmd,args);return cmd==='get_config'?
        {...r,experimentalThemes:true,themeEngine:true,themePack:'mint',pluginsEnabled:false}:r};
      h.themes_list=()=>[theme()];h.theme_load=()=>({theme:theme(),css:'/* MINT_'+rev+' */'});
      h['plugin:dialog|open']=()=>'/fixture/update.arbtheme';
      h.theme_install=()=>{window.rev=2;return 'mint'};
    """)
    p.wait_for_function("document.getElementById('theme-engine-css')?.textContent.includes('MINT_1')")
    p.locator('.side-item',has_text='Настройки').click()
    p.get_by_role('button',name='Установить тему',exact=True).click()
    p.locator('.theme-engine-card.on',has_text='Mint 2').wait_for()
    p.wait_for_function("document.getElementById('theme-engine-css')?.textContent.includes('MINT_2')")
    print('PASS active external theme reinstall applies new CSS without manual refresh',flush=True);p.close()

    for order in ("['A','B']", "['B','A']"):
        p=fresh(f"window.owners={order};"+"""
          h.plugin_sidebar=()=>{
            const poll=count('plugin_sidebar')>1;
            const items=owners.map(plugin=>({id:'home',
              title:poll && plugin==='A'?'Owner A refreshed':'Owner '+plugin,plugin,panel:'home'}));
            return poll?new Promise(resolve=>window.finishSidebarPoll=()=>resolve(items)):items;
          };
          h.plugin_ui_slot=({slot})=>({items:slot==='bottom.actions'?[
            {id:'open',label:'B opens home',plugin:'B',panel:'home'},
            {id:'open',label:'C has no panel',plugin:'C',panel:'home'}]:[]});
          h.plugin_panel_render=({plugin})=>({html:'<b>Panel of '+plugin+'</b>'});
          const invoke=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{const r=await invoke(cmd,args);
            return cmd==='get_config'?{...r,pluginsEnabled:true}:r};""")
        p.get_by_role('button',name='Owner B',exact=True).wait_for()
        p.get_by_role('button',name='B opens home',exact=True).click()
        panel=p.locator('.plugin-screen .screen-title',has_text='Owner B');panel.wait_for()
        p.frame_locator('iframe').get_by_text('Panel of B').wait_for()
        before=p.evaluate("count('plugin_panel_render')")
        p.wait_for_function("typeof finishSidebarPoll==='function'")
        p.evaluate("finishSidebarPoll()")
        p.get_by_role('button',name='Owner A refreshed',exact=True).wait_for()
        p.get_by_role('button',name='C has no panel',exact=True).click()
        p.evaluate("async()=>{await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))}")
        assert panel.is_visible() and p.evaluate("count('plugin_panel_render')")==before
        print('PASS slot navigation stays within its owner, including a missing target, order '+order,flush=True)
        p.close()


def round_five(fresh):
    common = """
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);return cmd==='get_config'?{...v,...window.patchConfig}:v;};
    """
    accounts = """
      window.chosen='Original'; const rows=['Original','NewSelection'].map(id=>({id,name:id,kind:'offline'}));
      window.patchConfig={activeAccount:'Original'};
      h.list_accounts=()=>rows.slice();
      h.set_active_account=({id})=>new Promise((res,rej)=>window.finish=(ok=true)=>{
        if(ok){chosen=id;res(null)}else{rej('Fixture disk error')}
      });
      h.launch_instance=()=>{window.launchedAs=chosen; return null};
    """
    for fail in (False, True):
        page = fresh(common + accounts)
        page.get_by_role('button', name='Аккаунты', exact=True).click()
        choice = page.locator('.acc-card', has_text='NewSelection')
        choice.get_by_role('button', name='Использовать', exact=True).click()
        page.wait_for_function("typeof finish==='function'")
        button = page.locator('.bottom-play')
        button.click()
        expect(button).not_to_have_text('ИГРАТЬ')
        assert page.evaluate("count('launch_instance')===0 && chosen==='Original'")
        page.evaluate("finish(" + str(not fail).lower() + ")")
        if fail:
            expect(page.locator('.toast', has_text='Fixture disk error')).to_be_visible()
            expect(button).to_contain_text('ИГРАТЬ')
            assert page.evaluate("count('launch_instance')===0 && chosen==='Original'")
            # Without another selection request, an explicit new Play can
            # start the last confirmed identity rather than staying blocked.
            button.click()
            page.wait_for_function("window.launchedAs==='Original'")
        else:
            expect(choice.get_by_role('button', name='Активный', exact=True)).to_be_visible()
            page.wait_for_function("window.launchedAs==='NewSelection'")
        assert page.evaluate("count('launch_instance')===1")
        print(f"PASS Play waits for persisted account selection; fail={fail}")
        page.close()

    plugin = """
      window.patchConfig={pluginsEnabled:true};
      window.enabled=true; window.installed=true;
      const panel={plugin:'alpha',id:'home',title:'Fixture panel',height:180};
      h.plugins_list=()=>installed?[{id:'alpha',name:'Fixture Plugin Alpha',version:'1.0',permissions:[],api:1,enabled}]:[];
      h.plugin_sidebar=()=>[];
      h.plugin_panels=()=>enabled&&installed?[panel]:[];
      h.plugin_sources=()=>[];
      const html={html:'<button type="button">Fixture panel action</button>'};
      h.plugin_panel_render=()=>window.deferPanel
        ?new Promise(ok=>window.finishPanel=()=>ok(html)):html;
      h.plugin_set_enabled=({enabled:on})=>{
        enabled=on;
        fire('plugin-event',{event:'plugins.changed',payload:{id:'alpha',action:'toggle',enabled:on}});
      };
      h.plugin_uninstall=()=>{
        installed=false;
        fire('plugin-event',{event:'plugins.changed',payload:{id:'alpha',action:'uninstall'}});
      };
    """
    for remove in (False, True):
        page = fresh(common + plugin)
        page.locator('.side-item', has_text='Настройки').click()
        card = page.get_by_role('button', name='Fixture panel', exact=False)
        stage = page.locator('.plugin-stage')
        if remove:
            page.evaluate("window.deferPanel=true")
            card.click()
            page.wait_for_function("typeof finishPanel==='function'")
            page.locator('.plugin-row', has_text='Fixture Plugin Alpha').get_by_role('button',name='Удалить').click()
            page.get_by_role('alertdialog', name='Удалить плагин?').get_by_role('button', name='Удалить').click()
            expect(card).to_have_count(0)
            page.evaluate("async ()=>{finishPanel(); await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}")
            assert page.evaluate("count('plugin_uninstall')===1")
        else:
            card.click()
            expect(stage.locator('iframe').content_frame.get_by_role('button', name='Fixture panel action')).to_be_visible()
            switch = page.get_by_role('switch', name='Fixture Plugin Alpha')
            switch.click()
            expect(switch).to_have_attribute('aria-checked','false')
            expect(card).to_have_count(0)
        expect(stage).to_have_count(0)
        print(f"PASS plugin owner removal or disable closes inline frame and discards late render; remove={remove}")
        page.close()

    page = fresh(common + accounts)
    page.get_by_role('button', name='Аккаунты', exact=True).click()
    trigger = page.get_by_role('button', name='+ Offline-аккаунт', exact=True)
    trigger.focus()
    page.keyboard.press('Enter')
    dialog = page.get_by_role('dialog', name='Добавить аккаунт', exact=True)
    expect(dialog.locator('input')).to_be_focused()
    dialog.get_by_role('button', name='Добавить', exact=True).focus()
    page.keyboard.press('Tab')
    expect(dialog.get_by_role('button', name='Назад')).to_be_focused()
    page.keyboard.press('Shift+Tab')
    expect(dialog.get_by_role('button', name='Добавить', exact=True)).to_be_focused()
    page.keyboard.press('Escape')
    expect(dialog).to_have_count(0)
    expect(trigger).to_be_focused()
    print("PASS account dialog starts at nick, traps keyboard in both directions and returns focus")
    trigger.press('Enter')
    dialog.get_by_role('button', name='Назад').click()
    provider = dialog.get_by_role('button', name='Offline-аккаунт', exact=False)
    expect(provider).to_be_focused()
    provider.press('Enter')
    expect(dialog.locator('input')).to_be_focused()
    dialog.get_by_role('button', name='Назад').click()
    expect(provider).to_be_focused()
    page.keyboard.press('Escape')
    expect(trigger).to_be_focused()
    print("PASS provider picker restores last provider on Back and original opener on Escape")
    page.close()

    login = """
      window.patchConfig={activeAccount:'Original'};
      const rows=[{id:'Original',name:'Original',kind:'offline'}];
      h.account_status=()=>'ok';
      h.list_accounts=()=>window.readFails?Promise.reject('Fixture read temporarily failed'):rows.slice();
      h.ely_login=()=>{
        const a={id:'Saved',name:'Saved',kind:'elyby'};
        if(!rows.some(x=>x.id===a.id)) rows.push(a);
        window.readFails=window.failOnRead && count('ely_login')===1;
        return a;
      };
      h.set_active_account=({id})=>{
        if(!window.failOnRead && count('set_active_account')===1) throw Error('Fixture selection temporarily failed');
        window.chosen=id;
      };
    """
    for on_read in (False, True):
        page = fresh(common + login + "window.failOnRead=" + str(on_read).lower() + ";")
        page.get_by_role('button', name='Аккаунты', exact=True).click()
        page.get_by_role('button', name='+ Ely.by', exact=True).click()
        dialog = page.get_by_role('dialog', name='Добавить аккаунт', exact=True)
        dialog.locator('input[type=text]').fill('fictional-user')
        dialog.locator('input[type=password]').fill('not-a-credential')
        dialog.get_by_role('button', name='Войти', exact=True).click()
        expect(dialog.get_by_role('alert')).to_contain_text('Fixture ')
        expect(dialog.get_by_role('heading', name='Аккаунт сохранён')).to_be_visible()
        expect(dialog.locator('input')).to_have_count(0)
        again = dialog.get_by_role('button', name='Повторить выбор аккаунта')
        expect(again).to_be_focused()
        assert page.evaluate("count('ely_login')===1")
        page.evaluate("window.readFails=false")
        again.click()
        expect(dialog).to_have_count(0)
        selects = 1 if on_read else 2
        assert page.evaluate(f"count('ely_login')===1 && count('set_active_account')==={selects} && chosen==='Saved'")
        print(f"PASS persisted login resumes without a second provider call; list failure={on_read}")
        page.close()



def round_six(fresh):
    common = """
    window.saved={activeAccount:'LocalA', closeOnLaunch:false, hideEmpty:false};
    const users=['LocalA','LocalB'].map(id=>({id,name:id,kind:'offline'}));
    h.list_accounts=()=>users.slice(); h.account_status=()=>'ok';
    const invoke=__TAURI_INTERNALS__.invoke;
    __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);return cmd==='get_config'?{...v,...saved}:v;};
    h.set_active_account=({id})=>{saved.activeAccount=id};
    h['plugin:opener|open_url']=()=>undefined;
"""
    def account(p, name):
        return p.locator('.acc-card', has_text=name)
    def open_accounts(p):
        p.get_by_role('button', name='Аккаунты', exact=True).click()
    def settle(p):
        p.evaluate("()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))")
    for fail in (False, True):
        p = fresh(common + """
            h['plugin:dialog|open']=()=>'/fixture/settings.json';
            h.import_settings=async()=>{const before=await __TAURI_INTERNALS__.invoke('get_config');
              return new Promise((ok,no)=>window.finishImport=(fail)=> {
                if(fail){no('Fixture import rejected');return;}
                saved.closeOnLaunch=true;saved.hideEmpty=true;
                ok({...before,closeOnLaunch:true,hideEmpty:true});
              });};
            h.launch_instance=()=>{window.launchedWith={...saved};return null};
            h.remove_account=({id})=>{window.deleted=id;users.splice(users.findIndex(a=>a.id===id),1);
              saved.activeAccount=users[0]?.id || null; return saved.activeAccount};
        """)
        p.locator('.side-item',has_text='Настройки').click()
        load=p.get_by_role('button',name='Импортировать настройки')
        load.click()
        p.wait_for_function("typeof finishImport==='function'")
        expect(load).to_be_disabled()
        play=p.locator('.bottom-play')
        play.click()
        settle(p)
        assert p.evaluate("count('launch_instance')===0")
        p.evaluate("(failure)=>finishImport(failure)",fail)
        expect(load).to_be_enabled()
        if fail:
            expect(p.locator('.toast',has_text='Fixture import rejected')).to_be_visible()
            expect(play).to_contain_text('ИГРАТЬ')
            assert p.evaluate("count('launch_instance')===0 && !saved.closeOnLaunch")
            play.click()
            p.wait_for_function("window.launchedWith?.closeOnLaunch===false")
        else:
            p.wait_for_function("window.launchedWith?.activeAccount==='LocalA' && launchedWith.closeOnLaunch")
            assert p.evaluate("count('launch_instance')===1")
            open_accounts(p)
            p.locator('#account-menu-trigger').click()
            p.locator('#account-menu').get_by_role('button',name='Выйти',exact=True).click()
            p.get_by_role('alertdialog').get_by_role('button',name='Выйти',exact=True).click()
            expect(account(p,'LocalA')).to_have_count(0)
            expect(account(p,'LocalB').get_by_role('button',name='Активный')).to_be_visible()
            assert p.evaluate("window.deleted==='LocalA' && saved.closeOnLaunch")
        print(f"PASS Play observes the already selected settings import; rejected={fail}",flush=True)
        p.close()

    p=fresh(common+"""
      h.ms_poll=()=>new Promise(r=>{
        window.commitMs=()=>{const a={id:'SavedMs',name:'SavedMs',kind:'microsoft'};
          users.push(a);window.replyMs=()=>r(a);};
      });
    """)
    open_accounts(p)
    expect(account(p,'LocalA').get_by_role('button',name='Активный')).to_be_visible()
    p.get_by_role('button',name='+ Microsoft',exact=True).click()
    p.wait_for_function("typeof commitMs==='function'")
    p.evaluate("commitMs()")
    p.get_by_role('dialog').get_by_role('button',name='Закрыть',exact=True).click()
    p.wait_for_function("count('ms_cancel')>=1")
    p.evaluate("replyMs()")
    expect(account(p,'SavedMs').get_by_role('button',name='Использовать')).to_be_visible()
    expect(account(p,'LocalA').get_by_role('button',name='Активный')).to_be_visible()
    assert p.evaluate("saved.activeAccount==='LocalA' && count('set_active_account')===0")
    print("PASS Microsoft success that won the commit race refreshes saved accounts without selecting one",flush=True)
    p.close()

    p=fresh(common+"""
      window.provider={id:'sample',plugin:'owner',name:'Fixture provider',fields:[{key:'login',label:'Fixture login',type:'text'}]};
      window.providerVisible=true;window.readFailed=false;
      h.plugin_auth_providers=()=>window.readFailed?Promise.reject('Fixture read failure'):
        window.providerVisible?[window.provider]:[];
    """)
    open_accounts(p)
    p.locator('#account-menu-trigger').click()
    p.locator('#account-menu').get_by_role('button',name='Добавить аккаунт').click()
    d=p.get_by_role('dialog')
    d.locator('.acc-card',has_text='Fixture provider').click()
    expect(d.get_by_role('heading',name='Fixture provider')).to_be_visible()
    d.locator('input').fill('fictional name')
    p.evaluate("window.providerVisible=false;fire('plugin-event',{event:'plugins.changed',payload:{id:'owner',action:'toggle',enabled:false}})")
    expect(d.get_by_role('alert')).to_contain_text('Этот способ входа больше недоступен')
    expect(d.locator('input')).to_have_count(0)
    p.evaluate("window.readFailed=true")
    retry=d.get_by_role('button',name='Повторить проверку')
    retry.click()
    expect(d.get_by_role('alert')).to_contain_text('Не удалось прочитать список способов входа')
    p.evaluate("window.readFailed=false;window.providerVisible=true")
    retry.click()
    expect(d.get_by_role('heading',name='Fixture provider')).to_be_visible()
    expect(d.locator('input')).to_have_value('')
    assert p.evaluate("count('plugin_auth_login')===0")
    print("PASS removed sign-in provider clears old fields, distinguishes read error and recovers on retry",flush=True)
    p.close()


def round_seven(fresh):
    common = """
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=async(cmd,args)=>{const v=await invoke(cmd,args);return cmd==='get_config' ?
        {...v,pluginsEnabled:true,experimentalThemes:true,themeEngine:true} : v;};
      h.plugin_logs=()=>[];
    """

    page = fresh(common + """
      window.providerReady=false;
      const provider={id:'fixture',plugin:'owner',name:'Fixture provider',fields:[{key:'login',label:'Fixture input',type:'text'}]};
      h.plugin_auth_providers=()=>providerReady?[provider]:Promise.reject('Temporary provider-list read error');
    """)
    page.locator('#account-menu-trigger').click()
    page.locator('#account-menu').get_by_role('button',name='Добавить аккаунт').click()
    dialog=page.get_by_role('dialog',name='Добавить аккаунт')
    expect(dialog.get_by_role('alert')).to_contain_text('Не удалось прочитать список способов входа')
    expect(dialog.locator('.acc-card')).to_have_count(4)
    page.evaluate("window.providerReady=true")
    retry=dialog.get_by_role('button',name='Повторить проверку')
    retry.focus()
    retry.press('Enter')
    expect(dialog.get_by_text('Fixture provider')).to_be_visible()
    expect(dialog.get_by_role('alert')).to_have_count(0)
    assert page.evaluate("count('plugin_auth_login')===0")
    print("PASS initial provider-list failure can recover in the same keyboard-accessible picker",flush=True)
    page.close()

    page = fresh(common + """
      const old={ts:1234,seq:1,level:'info',plugin:'LocalFixture',message:'old persisted row'};
      const fresh={ts:2345,seq:2,level:'info',plugin:'LocalFixture',message:'new live row'};
      window.logRows=[old];
      h.plugin_logs=()=>{const snapshot=logRows.slice();
        if(window.holdLogRead){window.holdLogRead=false;return new Promise(r=>window.finishLog=()=>r(snapshot));}
        return snapshot;
      };
      h.plugin_logs_clear=()=>{logRows=[];return new Promise(r=>window.finishClear=()=>r(1));};
      window.emitFresh=()=>{logRows.push(fresh);fire('plugin-event',{event:'log',payload:fresh});};
      window.emitOld=()=>fire('plugin-event',{event:'log',payload:old});
    """)
    page.locator('.side-item',has_text='Настройки').click()
    log=page.locator('.plugin-logs')
    expect(log.get_by_text('old persisted row')).to_be_visible()
    page.evaluate("window.holdLogRead=true")
    log.get_by_role('button',name='Обновить',exact=True).click()
    page.wait_for_function("typeof finishLog==='function'")
    log.get_by_role('button',name='Очистить',exact=True).click()
    page.wait_for_function("typeof finishClear==='function'")
    page.evaluate("emitFresh();finishClear()")
    expect(log.get_by_text('new live row')).to_be_visible()
    expect(log.get_by_text('old persisted row')).to_have_count(0)
    page.evaluate("""async()=>{finishLog();emitOld();
      await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}""")
    expect(log.get_by_text('old persisted row')).to_have_count(0)
    expect(log.get_by_text('new live row')).to_have_count(1)
    # A subsequent refresh and duplicate live delivery agree on native seq.
    log.get_by_role('button',name='Обновить',exact=True).click()
    page.evaluate("""async()=>{
      fire('plugin-event',{event:'log',payload:logRows[0]});
      await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}""")
    expect(log.get_by_text('new live row')).to_have_count(1)
    print("PASS log Clear rejects old refresh and old events but keeps one new message received before ACK",flush=True)
    page.close()

    page = fresh(common + """
      window.hasPanel=true;
      const side={id:'home',plugin:'LocalFixture',panel:'home',title:'Fixture global sidebar',label:'Fixture global sidebar'};
      const panel={id:'home',plugin:'LocalFixture',title:'Fixture body'};
      h.plugin_panels=()=>hasPanel?[panel]:Promise.reject('Fixture panel list read failure');
      h.plugin_sidebar=()=>{const snapshot=hasPanel?[side]:[];
        if(window.holdSide){window.holdSide=false;return new Promise(r=>window.finishSide=()=>r(snapshot));}
        return snapshot;};
      window.changePlugin=()=>fire('plugin-event',{event:'plugins.changed',payload:{id:'LocalFixture',action:'toggle'}});
    """)
    side=page.locator('#sb').get_by_text('Fixture global sidebar')
    expect(side).to_be_visible()
    page.wait_for_function("calls.some(([cmd,a])=>cmd==='plugin:event|listen'&&a.event==='plugin-event')")
    page.evaluate("window.holdSide=true;changePlugin()")
    page.wait_for_function("typeof finishSide==='function'")
    page.evaluate("window.hasPanel=false;changePlugin()")
    expect(side).to_have_count(0)
    page.evaluate("""async()=>{finishSide();await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}""")
    expect(side).to_have_count(0)
    page.evaluate("window.hasPanel=true;changePlugin()")
    expect(side).to_be_visible()
    print("PASS only latest global plugin sidebar applies, independently of a failed panel list",flush=True)
    page.close()

    page = fresh(common + """
      const pack={id:'mint-local',name:'Mint Fixture',colors:{bg:'#121212'},radius:8,layout:'default',dark:true};
      window.present=true;
      h.themes_list=()=>present?[pack]:[];
      h.theme_remove=()=>{present=false;return '/fixture/theme-backups/mint-local-pinned';};
    """)
    page.locator('.side-item',has_text='Настройки').click()
    card=page.locator('.theme-engine-card',has_text='Mint Fixture')
    expect(card).to_be_visible()
    card.get_by_role('button',name='Удалить',exact=True).click()
    confirmation=page.get_by_role('alertdialog')
    expect(confirmation).to_contain_text('Все её файлы останутся в папке резервных копий')
    confirmation.get_by_role('button',name='Отмена',exact=True).click()
    expect(card).to_be_visible()
    assert page.evaluate("count('theme_remove')===0")
    card.get_by_role('button',name='Удалить',exact=True).click()
    confirmation.get_by_role('button',name='Удалить',exact=True).click()
    expect(card).to_have_count(0)
    expect(page.locator('.toast')).to_contain_text('/fixture/theme-backups/mint-local-pinned')
    print("PASS theme removal discloses recovery, Cancel is inert, and success names its backup",flush=True)
    page.close()


def round_eight_global_import(fresh):
    for concurrent in (False, True):
        p=fresh(r"""
          const first='af01af01af01af01af01af01af01af01';
          const second='be02be02be02be02be02be02be02be02';
          const base=__TAURI_INTERNALS__.invoke('get_config');
          window.homeFixture={ [first]:{cover:'campfire',accent:'#994400'}, [second]:{cover:'the-end',accent:'#9977cc'} };
          h.list_instances=()=>[profile(first,'Fixture red'),profile(second,'Fixture blue')];
          h.get_config=async()=>({...await base,style:'melon-ice',homeProfiles:structuredClone(homeFixture)});
          h.set_config=({cfg,fields})=>{ if(fields.includes('homeProfiles')) homeFixture=structuredClone(cfg.homeProfiles); };
          h['plugin:dialog|open']=()=>'/fixture/global.json';
          h.import_settings=async()=>{
            const captured=await h.get_config();
            return new Promise(r=>window.finishGlobalImport=()=>r({...captured,style:'campfire',
              homeProfiles:{...captured.homeProfiles,[second]:{cover:'melon-ice',accent:'#338811'}}}));
          };
        """)
        p.locator('.bottom-cur').filter(has_text='Fixture red').wait_for()
        p.locator('.side-item',has_text='Настройки').click()
        p.get_by_role('button',name='Импортировать настройки',exact=True).click()
        p.wait_for_function("typeof finishGlobalImport==='function'")
        if concurrent:
            p.get_by_role('button',name='Главная',exact=True).click()
            p.get_by_role('button',name='Оформление профиля',exact=True).click()
            editor=p.get_by_role('form',name='Оформление профиля')
            editor.get_by_role('button',name='Край',exact=True).click()
            editor.get_by_role('button',name='#88bded',exact=True).click()
            editor.get_by_role('button',name='Сохранить',exact=True).click()
            editor.wait_for(state='detached')
            p.wait_for_function("Object.values(homeFixture)[0].accent==='#88bded'")
        p.evaluate("finishGlobalImport()")
        p.wait_for_function("document.querySelector('#win')?.dataset.style==='campfire'")
        if not concurrent:
            p.get_by_role('button',name='Главная',exact=True).click()
        expected='the-end' if concurrent else 'campfire'
        assert p.locator('.home-hero-feature').get_attribute('data-home-cover') == expected
        p.locator('.bottom-cur').click()
        p.locator('.bottom-pick').get_by_text('Fixture blue',exact=True).click()
        assert p.locator('.home-hero-feature').get_attribute('data-home-cover') == 'the-end'
        assert p.evaluate("Object.values(homeFixture)[1].cover==='the-end'")
        print("PASS global settings import preserves profile covers"+(" and newest acknowledged edit" if concurrent else ""),flush=True)
        p.close()


def main():
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get("FRONTEND_CHROMIUM"),
                                     args=["--no-sandbox"])
        page = browser.new_page(viewport={"width": 1300, "height": 900}, reduced_motion="reduce")
        page.set_default_timeout(6000)
        page.route("**/*", harness["local_assets"])
        page.add_init_script(harness["SETUP"])
        page.goto(harness["URL"])
        page.get_by_role("button", name="Аккаунты", exact=True).click()
        ely = page.get_by_role("button", name="+ Ely.by", exact=True)
        little = page.get_by_role("button", name="+ LittleSkin", exact=True)
        modal = page.locator(".mod")
        back = modal.get_by_role("button", name="Назад", exact=False)
        close = modal.get_by_role("button", name="Закрыть", exact=True)
        submit = modal.get_by_role("button", name="Войти", exact=True)
        # Go from Ely through Back to a different provider, without sending anything.
        ely.click()
        modal.locator("input[type=text]").fill("fake-ely")
        modal.locator("input[type=password]").fill("not-a-credential")
        back.click()
        modal.locator(".acc-card", has_text="LittleSkin").click()
        assert modal.locator("input[type=text]").input_value() == ""
        assert modal.locator("input[type=password]").input_value() == ""
        assert page.evaluate("count('little_login') + count('ely_login')") == 0
        print("PASS provider switch clears both fields", flush=True)
        # Real login UI, simulated provider offers public character IDs and later confirms one.
        page.evaluate("""() => {
          h.little_login = ({selected}) => selected ? {id:'local-b',name:'B'} : {profiles:[{id:'one', name:'Demo A'},{id:'two',name:'Demo B'}]};
          h.list_accounts=()=>[];
        }""")
        modal.locator("input[type=text]").fill("fixture")
        modal.locator("input[type=password]").fill("fixture")
        submit.click()
        modal.get_by_role("button", name="Demo B", exact=True).click()
        page.wait_for_function("calls.filter(c=>c[0]==='little_login').at(-1)?.[1]?.selected==='two'")
        modal.wait_for(state="hidden")
        print("PASS LittleSkin binds selected character", flush=True)
        # Old completion is released only after another form has accepted new input.
        page.evaluate("() => {h.ely_login = () => new Promise(resolve => {window.finishEly=resolve;});}")
        ely.click()
        modal.locator("input[type=text]").fill("old-fixture")
        modal.locator("input[type=password]").fill("fixture")
        submit.click()
        page.wait_for_function("typeof finishEly==='function'")
        close.click()
        little.click()
        modal.locator("input[type=text]").fill("new-fixture")
        page.evaluate("async () => {finishEly({id:'obsolete'}); await new Promise(r=>setTimeout(r,50));}")
        assert modal.locator("input[type=text]").input_value() == "new-fixture"
        print("PASS obsolete completion leaves current form alone", flush=True)
        back.click()
        page.evaluate("""() => {
          window.prov = [{id:'demo',plugin:'owner-one',name:'Demo provider'}];
          h.plugin_auth_providers = () => prov;
          fire('plugin-event',{event:'auth.registered',payload:{}});
        }""")
        modal.locator(".acc-card", has_text="Demo provider").click()
        modal.locator("input[type=password]").fill("fixture")
        page.evaluate("""() => {
          prov=[{id:'demo',plugin:'owner-two',name:'New provider'}];
          fire('plugin-event',{event:'plugins.changed',payload:{}});
        }""")
        modal.locator(".acc-card", has_text="New provider").click()
        assert modal.locator("input[type=password]").input_value() == ""
        assert page.evaluate("count('plugin_auth_login')") == 0
        print("PASS changed plugin ownership requires new credentials", flush=True)
        close.click()
        page.locator(".side-item", has_text="Настройки").click()
        # Two settings imports occur while the same React settings screen is mounted;
        # focusing and tabbing out must not restore either old model or blank text.
        page.evaluate("""() => {
          h["plugin:dialog|open"] = () => "/fixture/settings.json";
          h.get_java_versions = () => [];
          window.nextModel = "fixture/old";
          h.import_settings = async () => ({...await __TAURI_INTERNALS__.invoke("get_config"),
             aiProvider:"custom",aiBaseUrl:"https://example.invalid/v1",aiModel:nextModel});
          h.ai_models=()=>[];
        }""")
        load = page.get_by_role("button", name="Импортировать настройки", exact=True)
        load.click()
        field = page.locator(".ai-box input[list]")
        page.wait_for_function("document.querySelector('.ai-box input[list]')?.value==='fixture/old'")
        page.evaluate("window.nextModel='fixture/imported'")
        load.click()
        page.wait_for_function("document.querySelector('.ai-box input[list]')?.value==='fixture/imported'")
        count = page.evaluate("count('set_config')")
        field.focus()
        field.press("Tab")
        assert field.input_value() == "fixture/imported"
        assert page.evaluate("count('set_config')") == count
        print("PASS imported AI model survives focus and Tab", flush=True)
        page.close()

        # The same API used by Accounts/AddAccountModal keeps explicit selection
        # separate from saving a returned provider record.
        def fresh(setup):
            p = browser.new_page(viewport={"width": 1420, "height": 1000}, reduced_motion="reduce")
            p.set_default_timeout(6000)
            p.route("**/*", harness["local_assets"])
            p.add_init_script(harness["SETUP"] + setup)
            p.goto(harness["URL"])
            return p

        page = fresh("""
          window.chosen=null; const users=[];
          h.list_accounts=()=>users.slice(); h.account_status=()=>'ok';
          h.set_active_account=({id})=>{chosen=id;};
          h.ely_login=()=>new Promise(resolve=>window.finishOld=()=>{
             const a={id:'old',name:'OldDemo',kind:'elyby'}; users.push(a); resolve(a);});
          h.offline_add=({name})=>{const a={id:'new',name,kind:'offline'};users.push(a);return a;};
        """)
        page.get_by_role("button", name="Аккаунты", exact=True).click()
        page.get_by_role("button", name="+ Ely.by", exact=True).click()
        modal = page.locator(".mod")
        modal.locator("input[type=text]").fill("fixture")
        modal.locator("input[type=password]").fill("fixture")
        modal.get_by_role("button", name="Войти", exact=True).click()
        page.wait_for_function("typeof finishOld === 'function'")
        modal.get_by_role("button", name="Закрыть", exact=True).click()
        page.get_by_role("button", name="+ Offline-аккаунт", exact=True).click()
        modal.locator("input").fill("NewDemo")
        modal.get_by_role("button", name="Добавить", exact=True).click()
        modal.wait_for(state="hidden")
        page.evaluate("finishOld()")
        page.locator(".acc-card", has_text="OldDemo").wait_for()
        assert "NewDemo" in page.locator(".acc-card.on").inner_text()
        assert page.evaluate("chosen === 'new' && count('set_active_account') === 1")
        print("PASS a closed login cannot change the active account or hide a saved account")
        page.close()

        # Both provider records exist on disk, but the first get_accounts reply is
        # an older snapshot; resolve it while the newer refresh is still pending.
        page = fresh("""
          const users=[]; let hold=false; window.lists=[]; window.chosen=null;
          h.list_accounts=()=>{const snapshot=users.slice();
              return hold?new Promise(r=>lists.push(()=>r(snapshot))):snapshot;};
          h.account_status=()=>'ok'; h.set_active_account=({id})=>{chosen=id;};
          h.ely_login=()=>{const a={id:'old',name:'OldDemo',kind:'elyby'};
              users.push(a);hold=true;return a;};
          h.offline_add=({name})=>{const a={id:'new',name,kind:'offline'};users.push(a);return a;};
        """)
        page.get_by_role("button", name="Аккаунты", exact=True).click()
        page.get_by_role("button", name="+ Ely.by", exact=True).click()
        modal = page.locator(".mod")
        modal.locator("input[type=text]").fill("fixture")
        modal.locator("input[type=password]").fill("fixture")
        modal.get_by_role("button", name="Войти", exact=True).click()
        page.wait_for_function("lists.length===1")
        modal.get_by_role("button", name="Закрыть", exact=True).click()
        page.get_by_role("button", name="+ Offline-аккаунт", exact=True).click()
        modal.locator("input").fill("NewDemo")
        modal.get_by_role("button", name="Добавить", exact=True).click()
        page.wait_for_function("lists.length===2")
        page.evaluate("async()=>{lists[0]();await new Promise(r=>requestAnimationFrame(r));lists[1]();}")
        modal.wait_for(state="hidden")
        assert "NewDemo" in page.locator(".acc-card.on").inner_text()
        assert page.locator(".acc-card", has_text="OldDemo").count() == 1
        assert page.evaluate("chosen==='new' && count('set_active_account')===1")
        print("PASS overlapping provider refreshes retain both saved accounts")
        page.close()

        page = fresh("""
          h.plugin_panels=()=>[{id:'alpha',plugin:'P',title:'AlphaPanel'},{id:'beta',plugin:'Q',title:'BetaPanel'}];
          h.plugin_panel_render=({panel})=>new Promise(r=>(window.replies||={})[panel]=()=>r({html:'<p>'+panel+'_content</p>'}));
        """)
        page.locator(".side-item", has_text="Настройки").click()
        page.get_by_role("switch", name="Система плагинов").click()
        page.get_by_role("button", name="AlphaPanel").click()
        page.get_by_role("button", name="BetaPanel").click()
        page.evaluate("replies.beta()")
        page.wait_for_function("document.querySelector('.plugin-stage iframe')?.srcdoc.includes('beta_content')")
        page.evaluate("async ()=>{replies.alpha(); await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}")
        assert "beta_content" in page.locator(".plugin-stage iframe").get_attribute("srcdoc")
        print("PASS delayed panel A cannot appear under B")
        page.close()

        page = fresh("""
          const call=window.__TAURI_INTERNALS__.invoke;
          window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
            const r=await call(cmd,args);return cmd==='get_config'?{...r,experimentalThemes:true,style:'custom',
              custom:{sidebar:315,fontScale:1.28,pri:'#ff00ee'}}:r;};
          const pack={id:'alpine',name:'Alpine',colors:{bg:'#121212',pri:'#558855'},radius:8,layout:'some_layout',dark:true};
          h.themes_list=()=>[pack]; h.theme_load=()=>({theme:pack,css:'#win{--fixture:1;}'});
        """)
        page.locator(".side-item", has_text="Настройки").click()
        page.get_by_role("switch", name="Движок тем").click()
        card = page.locator(".theme-engine-card", has_text="Alpine")
        card.click()
        page.wait_for_function("document.getElementById('win').dataset.themeLayout==='some_layout'")
        page.get_by_role("button", name="Сбросить тему").click()
        page.wait_for_function("!document.getElementById('theme-engine-css')")
        saved = page.evaluate("calls.filter(c=>c[0]==='set_config').at(-1)[1].cfg")
        assert saved["custom"]["sidebar"]==315 and saved["custom"]["fontScale"]==1.28 and saved["custom"]["pri"]=="#ff00ee"
        print("PASS applying and resetting a package preserves the personal theme")
        page.get_by_role("switch", name="Движок тем").click()
        card.click()
        page.wait_for_function("document.getElementById('theme-engine-css') !== null")
        page.locator(".theme-sum").click()
        page.locator(".tcard", has_text="Dracula").first.click()
        page.wait_for_function("!document.getElementById('theme-engine-css') && !document.getElementById('win').dataset.themeLayout")
        assert page.locator(".theme-now b").inner_text()=="Dracula"
        print("PASS builtin theme selection discards external CSS and layout")
        page.close()
        round_two(fresh)
        round_three(fresh)
        round_four(fresh)
        round_five(fresh)
        round_six(fresh)
        round_seven(fresh)
        round_eight_global_import(fresh)
        browser.close()

if __name__ == "__main__":
    main()
