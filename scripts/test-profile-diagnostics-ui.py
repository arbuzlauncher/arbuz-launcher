"""Production UI regression checks; neutral local IPC/storage/clipboard mocks."""

import os
import runpy
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


helpers = runpy.run_path(str(Path(__file__).with_name("test-profile-workflows.py")))
mount, profile, tab = (helpers[key] for key in ("mount", "profile", "tab"))


def change_minimum(page):
    slider = page.locator('input[type="range"]').first
    slider.focus()
    slider.press("ArrowRight")


def diagnostic_memory_reconciles_without_resaving_stale_maximum(browser):
    for late_reply in (False, True):
        page = mount(browser, """
          window.disk = profile('a','Profile A');
          h.list_instances=()=>[structuredClone(disk)];
          h.analyze_logs=()=>({found:true,file:'latest.log',journal:[],findings:[{
            id:'oom',title:'Fixture OOM',severity:'error',detail:'fixture',
            fixes:[{kind:'increase_ram',label:'Увеличить память на 2 ГБ'}]
          }]});
          h.log_apply_fix=()=>{disk.ramMaxMb+=2048; const result=structuredClone(disk);
            return window.delayFix ? new Promise(r=>window.finishFix=()=>r(result)) : result};
          h.update_instance=({patch})=>Object.assign(disk,patch);
        """)
        page.evaluate("delayed => window.delayFix=delayed", late_reply)
        profile(page)
        tab(page, "Логи")
        page.get_by_role("button", name="Увеличить память на 2 ГБ", exact=True).click()
        if late_reply:
            page.wait_for_function("typeof finishFix==='function'")
            tab(page, "Java и память")
            expect(page.locator('input[type="range"]').nth(1)).to_have_value("2048")
            change_minimum(page)
            page.wait_for_function("disk.ramMinMb===1024 && disk.ramMaxMb===4096")
            page.evaluate("finishFix()")
        else:
            page.wait_for_function("count('analyze_logs')>1")
            tab(page, "Java и память")
            change_minimum(page)
            page.wait_for_function("disk.ramMinMb===1024 && disk.ramMaxMb===4096")
        expect(page.locator('input[type="range"]').nth(1)).to_have_value("4096")
        expect(page.locator('input[type="range"]').first).to_have_value("1024")
        assert page.evaluate("""calls.filter(([cmd])=>cmd==='update_instance')
            .every(([,args])=>!('ramMaxMb' in args.patch))""")
        page.close()


REPORT_FIXTURE = """
  window.srcReport='inspected fixture A';
  window.snapshots={};
  window.choosePath='/fixture/report.txt';
  h.analyze_logs=()=>({found:false,journal:[],findings:[]});
  h.log_support_snapshot=()=>{
    const token='snapshot-'+count('log_support_snapshot');
    snapshots[token]=srcReport;
    return {token,text:srcReport};
  };
  h.log_save_report=({snapshot})=>{window.savedReport=snapshots[snapshot] || srcReport};
  h['plugin:dialog|save']=()=>choosePath;
  Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{window.copiedReport=text}}});
"""


def save_and_copy_use_inspected_report_not_live_logs(browser):
    page = mount(browser, REPORT_FIXTURE)
    profile(page)
    tab(page, "Логи")
    make = page.get_by_role("button", name="Собрать", exact=True)
    make.click()
    preview = page.locator("textarea.logs-report")
    expect(preview).to_have_value("inspected fixture A")
    page.evaluate("window.srcReport='new fixture B'")
    page.get_by_role("button", name="Копировать", exact=True).click()
    page.wait_for_function("copiedReport==='inspected fixture A'")
    page.get_by_role("button", name="Сохранить", exact=True).click()
    page.wait_for_function("savedReport==='inspected fixture A'")
    assert page.evaluate("count('log_support_snapshot') === 1")
    expect(preview).to_have_value("inspected fixture A")
    make.click()
    expect(preview).to_have_value("new fixture B")
    page.close()


def saving_without_preview_generates_only_after_dialog_confirmation(browser):
    page = mount(browser, REPORT_FIXTURE)
    profile(page)
    tab(page, "Логи")
    save = page.get_by_role("button", name="Сохранить", exact=True)
    page.evaluate("window.choosePath=null")
    save.click()
    expect(save).to_be_enabled()
    assert page.evaluate("count('log_support_snapshot') === 0 && count('log_save_report') === 0")
    page.evaluate("window.choosePath='/fixture/report.txt'")
    save.click()
    page.wait_for_function("window.savedReport==='inspected fixture A'")
    expect(page.locator("textarea.logs-report")).to_have_value("inspected fixture A")
    assert page.evaluate("count('log_support_snapshot') === 1 && count('log_save_report') === 1")
    page.close()


def benchmark_history_error_can_retry_and_save_failure_is_visible(browser):
    page = mount(browser, """
      h.benchmark_list=()=>count('benchmark_list')===1 ? Promise.reject('cannot read fixture history') : [];
    """)
    profile(page)
    tab(page, "Бенчмарк")
    expect(page.get_by_role("alert")).to_contain_text("cannot read fixture history")
    expect(page.get_by_text("Прогонов ещё не было.", exact=True)).to_have_count(0)
    page.get_by_role("button", name="Перепроверить", exact=True).click()
    expect(page.get_by_text("Прогонов ещё не было.", exact=True)).to_be_visible()
    page.evaluate("fire('bench-save-error','fixture benchmark was not saved')")
    expect(page.locator(".toast")).to_contain_text("fixture benchmark was not saved")
    page.close()


def completed_deletion_with_cleanup_pending_is_not_rejected(browser):
    page = mount(browser, "h.delete_instance=()=> 'Profile deleted; cleanup pending';")
    profile(page)
    page.get_by_role("button", name="Удалить профиль", exact=True).click()
    page.get_by_role("alertdialog").get_by_role("button", name="Удалить", exact=True).click()
    expect(page.locator(".toast")).to_contain_text("Profile deleted; cleanup pending")
    page.get_by_role("button", name="Установки", exact=True).click()
    expect(page.locator(".inst-main", has_text="Profile A")).to_have_count(0)
    expect(page.locator(".inst-main", has_text="Profile B")).to_have_count(1)
    page.close()


def coop_room_snapshot_respects_create_and_stop(browser):
    page = mount(browser, """
      window.backendRoom=null;
      h.net_active=()=>null;
      h.p2p_notice=()=>null;
      h.p2p_room_state=()=>null;
      h.p2p_active=()=>{
        if (window.delayVacant) {
          window.delayVacant=false;
          return new Promise(r=>window.finishOldRoomRead=()=>r(null));
        }
        if (window.delayPoll) {
          window.delayPoll=false;
          const old=backendRoom;
          return new Promise(r=>window.finishPoll=()=>r(old));
        }
        return backendRoom;
      };
      h.p2p_room=({id})=>{return window.backendRoom={
        code:'MOCK-ROOM',hosting:true,waiting:true,port:0,local:'',profileId:id
      };};
      h.p2p_stop=()=>{window.backendRoom=null};
    """)
    profile(page)
    page.clock.install()
    page.get_by_role('button', name='Co-op', exact=True).click()
    create = page.get_by_role('button', name='Создать комнату', exact=True)
    expect(create).to_be_enabled()
    page.evaluate("window.delayVacant=true")
    page.clock.fast_forward(2500)
    page.wait_for_function("typeof finishOldRoomRead==='function'")
    create.click()
    code = page.get_by_text('MOCK-ROOM', exact=True)
    stop = page.get_by_role('button', name='Остановить канал', exact=True)
    expect(code).to_be_visible()
    page.evaluate("finishOldRoomRead()")
    page.wait_for_function("count('p2p_active')>=2")
    expect(code).to_be_visible()
    expect(stop).to_be_visible()
    page.evaluate("window.delayPoll=true")
    page.clock.fast_forward(2500)
    page.wait_for_function("typeof finishPoll==='function'")
    stop.click()
    expect(code).to_have_count(0)
    page.evaluate("finishPoll()")
    page.clock.fast_forward(2500)
    expect(code).to_have_count(0)
    assert page.evaluate("backendRoom===null && count('p2p_stop')===1")
    page.close()


def coop_labels_and_selects_the_room_profile(browser):
    page = mount(browser, """
      window.backendRoom=null;
      h.p2p_active=()=>backendRoom;
      h.net_active=()=>null;
      h.p2p_notice=()=>null;
      h.p2p_room_state=()=>null;
      h.p2p_room=({id})=>{return window.backendRoom={
        code:'MOCK-ROOM',hosting:true,waiting:true,port:0,local:'',profileId:id
      };};
    """)
    profile(page)
    page.get_by_role('button', name='Co-op', exact=True).click()
    page.get_by_role('button', name='Создать комнату', exact=True).click()
    expect(page.get_by_text('Профиль комнаты: Profile A', exact=True)).to_be_visible()
    page.locator('.bottom-cur').click()
    page.locator('.bottom-pick').get_by_text('Profile B', exact=True).click()
    expect(page.locator('.bottom-cur')).to_contain_text('Profile B')
    page.get_by_role('button', name='Co-op', exact=True).click()
    expect(page.get_by_text('Профиль комнаты: Profile A', exact=True)).to_be_visible()
    page.get_by_role('button', name='Выбрать профиль комнаты', exact=True).click()
    expect(page.locator('.bottom-cur')).to_contain_text('Profile A')
    expect(page.get_by_text('MOCK-ROOM', exact=True)).to_be_visible()
    assert page.evaluate("count('p2p_room')===1 && backendRoom.profileId==='a'")
    page.close()


def sync_option_keyboard_and_deleted_master(browser):
    page = mount(browser, """
      window.instances=[profile('a','Profile A'),profile('b','Profile B')];
      h.list_instances=()=>instances;
      h.sync_master_options=()=>({gamma:'1.0'});
      h.delete_instance=({id})=>{window.instances=instances.filter(x=>x.id!==id);return null;};
      h.set_config=({cfg})=>{window.lastConfig=cfg;};
    """)
    profile(page)
    tab(page, 'Синхронизация')
    page.get_by_label('Главный профиль', exact=True).select_option('a')
    check = page.get_by_role('checkbox', name='gamma', exact=True)
    page.get_by_placeholder('Поиск ключа…').focus()
    page.keyboard.press('Tab')
    expect(check).to_be_focused()
    page.keyboard.press('Space')
    expect(check).to_be_checked()
    expect(page.get_by_text('выбрано: 1', exact=True)).to_be_visible()
    page.get_by_role('switch', name='Список серверов (servers.dat)', exact=True).click()
    page.wait_for_function("window.lastConfig?.sync?.master==='a' && lastConfig.sync.keys[0]==='gamma' && lastConfig.sync.serversDat")
    tab(page, 'Общие')
    page.get_by_role('button', name='Удалить профиль', exact=True).click()
    page.get_by_role('alertdialog').get_by_role('button', name='Удалить', exact=True).click()
    page.wait_for_function("window.lastConfig?.sync?.master==='' && !lastConfig.sync.keys.length && !lastConfig.sync.serversDat")
    page.get_by_role('button', name='Установки', exact=True).click()
    page.locator('.inst-main', has_text='Profile B').click()
    tab(page, 'Синхронизация')
    expect(page.get_by_label('Главный профиль', exact=True)).to_have_value('')
    expect(page.get_by_text('Синхронизация выключена: главный профиль не выбран.', exact=True)).to_be_visible()
    page.close()


def startup_with_missing_master_is_inactive_and_can_select_another(browser):
    page = mount(browser, """
      const original=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
          const value=await original(cmd,args);
          return cmd==='get_config'?{...value,sync:{master:'missing-profile',keys:['gamma'],serversDat:true}}:value;
      };
      h.sync_master_options=()=>({gamma:'1.0'});
    """)
    profile(page)
    tab(page, 'Синхронизация')
    picker = page.get_by_label('Главный профиль', exact=True)
    expect(picker.locator('option:checked')).to_have_text('Главный профиль недоступен')
    expect(page.get_by_role('status').filter(has_text='Главный профиль недоступен')).to_be_visible()
    expect(page.get_by_role('switch', name='Список серверов (servers.dat)', exact=True)).to_be_disabled()
    assert page.evaluate("count('sync_master_options')===0")
    picker.select_option('b')
    expect(page.get_by_role('checkbox', name='gamma', exact=True)).not_to_be_checked()
    toggle = page.get_by_role('switch', name='Список серверов (servers.dat)', exact=True)
    expect(toggle).to_be_enabled()
    expect(toggle).not_to_be_checked()
    page.close()


def worlds_shows_broken_metadata_but_disables_play_and_benchmark(browser):
    page = mount(browser, """
      h.list_worlds=()=>[
        {name:'Healthy World',dir:'healthy',mode:'survival',lastPlayedMs:1},
        {name:'damaged',dir:'damaged',mode:'',lastPlayedMs:0,metadataUnreadable:true}
      ];
    """)
    profile(page)
    tab(page, 'Миры')
    broken = page.locator('.lr', has_text='saves/damaged')
    expect(broken).to_contain_text('Не удалось прочитать данные мира.')
    expect(broken.get_by_role('button', name='Играть', exact=True)).to_be_disabled()
    expect(page.locator('.lr', has_text='saves/healthy').get_by_role('button', name='Играть', exact=True)).to_be_enabled()
    tab(page, 'Бенчмарк')
    expect(page.locator('option[value="damaged"]')).to_be_disabled()
    expect(page.locator('option[value="healthy"]')).to_be_enabled()
    assert page.evaluate("count('launch_instance')===0")
    page.close()


def router_mapping_owner_visible_after_switch_and_closes_that_owner(browser):
    page = mount(browser, '''
      window.mapping={profileId:'a',port:21345,host:'192.0.2.42',local:'192.0.2.43:21345'};
      h.net_active=()=>mapping;
      h.p2p_active=h.p2p_notice=h.p2p_room_state=()=>null;
      h.lan_port=()=>23145;
      h.net_unshare=({id})=>{if(id!==mapping?.profileId) throw Error('wrong owner');window.mapping=null;};
      h.net_share=({id,port})=>(window.mapping={profileId:id,port,host:'192.0.2.50',local:'192.0.2.51:23145'});
    ''')
    profile(page)
    coop = page.get_by_role('button', name='Co-op', exact=True)
    coop.click()
    expect(page.get_by_text('Профиль доступа через роутер: Profile A', exact=True)).to_be_visible()
    page.locator('.bottom-cur').click()
    page.locator('.bottom-pick').get_by_text('Profile B', exact=True).click()
    coop.click()
    expect(page.get_by_text('192.0.2.42:21345', exact=True)).to_be_visible()
    expect(page.get_by_text('Профиль доступа через роутер: Profile A', exact=True)).to_be_visible()
    open_share = page.get_by_role('button', name='Открыть доступ', exact=True)
    expect(open_share).to_have_count(0)
    assert page.evaluate("count('net_unshare')===0 && count('net_share')===0")
    page.get_by_role('button', name='Закрыть доступ', exact=True).click()
    expect(open_share).to_be_enabled()
    assert page.evaluate("count('net_unshare')===1 && calls.find(([name])=>name==='net_unshare')[1].id==='a'")
    open_share.click()
    expect(page.get_by_text('Профиль доступа через роутер: Profile B', exact=True)).to_be_visible()
    assert page.evaluate("count('net_share')===1 && calls.find(([name])=>name==='net_share')[1].id==='b'")
    page.close()


def router_mapping_read_failure_stays_unknown_until_confirmed_empty(browser):
    page = mount(browser, '''
      window.mapping={profileId:'a',port:21345,host:'192.0.2.42',local:'192.0.2.43:21345'};
      h.net_active=()=>window.readFault?Promise.reject('fixture IPC read fault'):mapping;
      h.p2p_active=h.p2p_notice=h.p2p_room_state=()=>null;
    ''')
    profile(page)
    page.get_by_role('button', name='Co-op', exact=True).click()
    close = page.get_by_role('button', name='Закрыть доступ', exact=True)
    expect(close).to_be_visible()
    page.clock.install()
    page.evaluate('window.readFault=true')
    page.clock.fast_forward(3500)
    status = page.get_by_role('status').filter(has_text='Не удалось проверить доступ через роутер')
    expect(status).to_be_visible()
    expect(close).to_be_visible()
    expect(page.get_by_text('192.0.2.42:21345', exact=True)).to_be_visible()
    expect(page.get_by_role('button', name='Открыть доступ', exact=True)).to_have_count(0)
    expect(page.get_by_role('button', name='Скопировать', exact=True)).to_be_disabled()
    assert page.evaluate("mapping!==null && count('net_unshare')===0")
    page.evaluate('window.readFault=false; window.mapping=null;')
    page.get_by_role('button', name='Повторить', exact=True).click()
    expect(page.get_by_role('button', name='Открыть доступ', exact=True)).to_be_enabled()
    expect(status).to_have_count(0)
    expect(close).to_have_count(0)
    page.close()


def pending_coop_create_survives_remount_and_requires_explicit_stop(browser):
    page = mount(browser, '''
      window.backendRoom=null;
      h.p2p_active=()=>backendRoom;
      h.p2p_room_state=h.p2p_notice=h.net_active=()=>null;
      h.p2p_room=({id})=>{
        const room={code:'ROOM-'+id,local:'',port:0,waiting:true,hosting:true,profileId:id};
        if(id==='a') return new Promise(r=>window.finishRoom=()=>r(window.backendRoom=room));
        return window.backendRoom=room;
      };
      h.p2p_stop=()=>{window.backendRoom=null};
    ''')
    profile(page)
    coop = page.get_by_role('button', name='Co-op', exact=True)
    create = page.get_by_role('button', name='Создать комнату', exact=True)
    coop.click()
    create.click()
    page.wait_for_function("typeof finishRoom==='function'")
    page.get_by_role('button',name='Установки',exact=True).click()
    page.locator('.bottom-cur').click()
    page.locator('.bottom-pick').get_by_text('Profile B', exact=True).click()
    coop.click()
    expect(page.get_by_role('button', name='Соединяю…', exact=True)).to_be_disabled()
    expect(page.get_by_role('button', name='Подключиться по коду', exact=True)).to_be_disabled()
    assert page.evaluate("count('p2p_room')===1")
    page.evaluate("finishRoom()")
    expect(page.get_by_text('ROOM-a',exact=True)).to_be_visible()
    expect(page.get_by_text('Профиль комнаты: Profile A',exact=True)).to_be_visible()
    expect(create).to_have_count(0)
    page.get_by_role('button',name='Остановить канал',exact=True).click()
    create.click()
    expect(page.get_by_text('ROOM-b',exact=True)).to_be_visible()
    assert page.evaluate("count('p2p_room')===2 && count('p2p_stop')===1")
    page.close()


def pending_room_failure_reaches_a_remounted_card(browser):
    page = mount(browser, '''
       h.net_active=()=>null; h.p2p_active=()=>null; h.p2p_notice=()=>null;
       h.p2p_room=()=>new Promise((_,no)=>window.rejectRoom=()=>no('fixture: relay temporarily unavailable'));
    ''')
    profile(page)
    coop = page.get_by_role('button', name='Co-op', exact=True)
    coop.click()
    create = page.get_by_role('button', name='Создать комнату', exact=True)
    create.click()
    page.wait_for_function("typeof rejectRoom==='function'")
    page.locator('#sb').get_by_role('button', name='Установки', exact=True).click()
    expect(page.locator('.inst-main', has_text='Profile A')).to_be_visible()
    coop.click()
    expect(page.get_by_role('button', name='Соединяю…', exact=True)).to_be_disabled()
    page.evaluate('rejectRoom()')
    expect(create).to_be_enabled()
    expect(page.get_by_role('alert')).to_contain_text('fixture: relay temporarily unavailable')
    assert page.evaluate("count('p2p_room')===1")
    create.click()
    expect(page.get_by_role('alert')).to_have_count(0)
    page.evaluate('rejectRoom()')
    expect(page.get_by_role('alert')).to_contain_text('fixture: relay temporarily unavailable')
    page.close()


def room_status_distinguishes_initial_unknown_vacant_and_active(browser):
    page = mount(browser, '''
      window.backendRoom={hosting:true,waiting:true,code:'NEUTRAL-ROOM',port:0,local:'',profileId:'a'};
      window.roomReadFails=true;
      h.net_active=()=>null; h.p2p_notice=()=>null;
      h.p2p_active=()=>count('p2p_active')===1 ?
        new Promise((_,no)=>window.rejectRead=()=>no('fixture: cannot read room status')) :
        roomReadFails?Promise.reject('fixture: cannot read room status'):backendRoom;
      h.p2p_room_state=()=>({players:[],admin:0,me:0,host:'Fixture'});
      h.p2p_stop=()=>{window.backendRoom=null};
    ''')
    profile(page)
    page.clock.install()
    page.get_by_role('button', name='Co-op', exact=True).click()
    page.wait_for_function("typeof rejectRead==='function'")
    create = page.get_by_role('button', name='Создать комнату', exact=True)
    join = page.get_by_role('button', name='Подключиться по коду', exact=True)
    expect(page.get_by_role('status').filter(has_text='Проверяю состояние комнаты…')).to_be_visible()
    expect(create).to_be_disabled()
    expect(join).to_be_disabled()
    page.evaluate('rejectRead()')
    unknown = page.get_by_role('status').filter(has_text='Не удалось проверить состояние комнаты.')
    expect(unknown).to_be_visible()
    expect(create).to_be_disabled()
    expect(join).to_be_disabled()
    assert page.evaluate("count('p2p_room')===0")
    page.evaluate('window.roomReadFails=false')
    retry = page.get_by_role('button', name='Повторить', exact=True)
    retry.click()
    stop = page.get_by_role('button', name='Остановить канал', exact=True)
    expect(stop).to_be_enabled()
    expect(page.get_by_text('NEUTRAL-ROOM', exact=True)).to_be_visible()
    page.evaluate('window.roomReadFails=true')
    page.clock.fast_forward(2500)
    expect(unknown).to_be_visible()
    expect(stop).to_be_enabled()
    expect(page.get_by_text('NEUTRAL-ROOM', exact=True)).to_be_visible()
    page.evaluate('window.roomReadFails=false')
    stop.click()
    expect(create).to_be_enabled()
    expect(join).to_be_enabled()
    expect(unknown).to_have_count(0)
    page.close()


def room_host_reclaims_delegation_without_disconnecting_friends(browser):
    page = mount(browser, '''
      window.fixtureAdmin=0;
      h.net_active=()=>null; h.p2p_notice=()=>null;
      h.p2p_active=()=>({hosting:true,waiting:true,code:'NEUTRAL-ROOM',port:0,local:'',profileId:'a'});
      h.p2p_room_state=()=>({players:[{slot:0,name:'Fixture Host'},{slot:1,name:'First friend'},{slot:2,name:'Second friend'}],
          admin:fixtureAdmin,me:0,host:'Fixture Host'});
      h.p2p_admin=({slot})=>{window.fixtureAdmin=slot};
    ''')
    profile(page)
    page.get_by_role('button', name='Co-op', exact=True).click()
    host = page.locator('.room-row', has_text='Fixture Host')
    guest = page.locator('.room-row', has_text='First friend')
    reclaim = host.get_by_role('button', name='Вернуть себе права', exact=True)
    expect(host.get_by_text('владелец', exact=True)).to_be_visible()
    expect(reclaim).to_have_count(0)
    guest.get_by_role('button', name='Права', exact=True).click()
    expect(guest.get_by_text('владелец', exact=True)).to_be_visible()
    reclaim.click()
    expect(host.get_by_text('владелец', exact=True)).to_be_visible()
    expect(reclaim).to_have_count(0)
    expect(guest.get_by_text('First friend', exact=True)).to_be_visible()
    expect(page.get_by_text('Second friend', exact=True)).to_be_visible()
    assert page.evaluate("calls.filter(c=>c[0]==='p2p_admin').map(c=>c[1].slot)")==[1, 0]
    assert page.evaluate("count('p2p_stop')===0 && count('p2p_kick')===0")
    page.close()


def benchmark_distinguishes_unavailable_worlds_and_retries_in_place(browser):
    page = mount(browser, '''
       window.fixtureWorldError=true;
       h.list_worlds=()=>fixtureWorldError?Promise.reject('fixture: external saves drive unavailable'):[
         {dir:'kept-world',name:'Kept fixture world',mode:'survival',lastPlayedMs:1}];
       h.benchmark_list=()=>[];
    ''')
    profile(page)
    tab(page, 'Бенчмарк')
    error = page.get_by_role('alert')
    expect(error).to_contain_text('fixture: external saves drive unavailable')
    menu = page.get_by_label('Сценарий', exact=True)
    expect(menu.locator('option')).to_have_count(1)
    expect(page.get_by_role('button', name='Запустить бенчмарк', exact=True)).to_be_enabled()
    page.evaluate('window.fixtureWorldError=false')
    error.get_by_role('button', name='Повторить', exact=True).click()
    expect(menu.locator("option[value='kept-world']")).to_be_attached()
    expect(error).to_have_count(0)
    menu.select_option('kept-world')
    expect(menu).to_have_value('kept-world')
    assert page.evaluate("count('list_worlds')>=2")
    page.close()


def expanding_saved_servers_keeps_inflight_probes(browser):
    page = mount(browser, '''
       window.heldPings=[];
       window.activePings=0; window.maxPings=0; window.holdBatch=true;
       const answer={online:true,version:'fixture',playersOnline:1,playersMax:2,motd:'Neutral',latencyMs:1};
       h.servers_dat_list=()=>Array.from({length:82},(_,i)=>({name:'Row '+i,ip:'fixture-'+i+'.invalid'}));
       h.server_ping=({ip})=>{
         if (!holdBatch) return answer;
         activePings++; maxPings=Math.max(maxPings,activePings);
         return new Promise(r=>heldPings.push(()=>{activePings--;r(answer)}));
       };
    ''')
    profile(page)
    tab(page, 'Серверы')
    page.wait_for_function("count('server_ping')===6")
    expect(page.get_by_text('Row 81', exact=True)).to_have_count(0)
    page.get_by_role('button', name='Ещё серверы', exact=True).click()
    expect(page.get_by_text('Row 81', exact=True)).to_be_visible()
    page.evaluate('()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))')
    assert page.evaluate("count('server_ping')===6 && maxPings===6")
    page.evaluate('window.holdBatch=false; heldPings.forEach(done=>done())')
    expect(page.get_by_text('проверяю…', exact=True)).to_have_count(0)
    assert page.evaluate("count('server_ping')===82")
    ip = page.evaluate("calls.filter(c=>c[0]==='server_ping').map(c=>c[1].ip)")
    assert len(set(ip)) == 82, ip
    page.close()


def crash_diagnosis_retries_locally_without_accepting_stale_previous_result(browser):
    page = mount(browser, '''
      window.showDiagnosis=(id)=>({found:true,kind:'memory',title:'Fixture recovered '+id,
        summary:'Fixture memory',excerpt:[],suspects:[],hints:[]});
      h.diagnose_crash=({id})=>{
        if(id==='a' && count('diagnose_crash')===1) return Promise.reject('fixture report temporarily unavailable');
        if(id==='a' && window.slowRetry) return new Promise(r=>window.finishRetry=()=>r(showDiagnosis(id)));
        return showDiagnosis(id);
      };
    ''')
    profile(page)
    page.evaluate("fire('game-exit',{id:'a',code:1})")
    modal = page.locator('.mod.crash')
    error = modal.get_by_role('alert')
    expect(error).to_contain_text('fixture report temporarily unavailable')
    page.evaluate('window.slowRetry=true')
    modal.get_by_role('button',name='Перепроверить',exact=True).click()
    page.wait_for_function("typeof finishRetry==='function'")
    page.evaluate("fire('game-exit',{id:'b',code:1})")
    expect(modal.get_by_text('Fixture recovered b',exact=True)).to_be_visible()
    page.evaluate("finishRetry()")
    expect(modal.get_by_text('Fixture recovered b',exact=True)).to_be_visible()
    expect(modal.get_by_text('Fixture recovered a',exact=True)).to_have_count(0)
    assert page.evaluate("calls.filter(([k])=>k==='diagnose_crash').map(([,a])=>a.id).join(',')==='a,a,b' && count('ai_diagnose_crash')===0")
    page.close()


def journal_warnings_are_not_empty_history_and_keep_good_rows(browser):
    page = mount(browser, '''
      h.analyze_logs=()=>({found:false,findings:[],journal:window.goodJournal?
        [{instanceId:'a',started:1,ended:2,exitCode:0,log:'fixture-good.log'}]:[],
        journalWarnings:window.restoreJournal?[]:['fixture invalid journal entry']});
    ''')
    profile(page); tab(page,'Логи')
    warning = page.get_by_role('alert').filter(has_text='Часть журнала запусков недоступна')
    empty = page.get_by_text('Пока нет записей: запустите игру.',exact=True)
    retry = page.get_by_role('button',name='Перепроверить',exact=True)
    expect(warning).to_contain_text('fixture invalid journal entry')
    expect(empty).to_have_count(0)
    page.evaluate('window.goodJournal=true')
    retry.click()
    expect(warning).to_be_visible()
    expect(page.get_by_text('fixture-good.log',exact=True)).to_be_visible()
    page.evaluate('window.restoreJournal=true')
    retry.click()
    expect(warning).to_have_count(0)
    expect(page.get_by_text('fixture-good.log',exact=True)).to_be_visible()
    page.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.getenv("FRONTEND_CHROMIUM"),
                                     args=["--no-sandbox", "--disable-dev-shm-usage"])
        for case in (
            diagnostic_memory_reconciles_without_resaving_stale_maximum,
            save_and_copy_use_inspected_report_not_live_logs,
            saving_without_preview_generates_only_after_dialog_confirmation,
            benchmark_history_error_can_retry_and_save_failure_is_visible,
            completed_deletion_with_cleanup_pending_is_not_rejected,
            coop_room_snapshot_respects_create_and_stop,
            coop_labels_and_selects_the_room_profile,
            sync_option_keyboard_and_deleted_master,
            startup_with_missing_master_is_inactive_and_can_select_another,
            worlds_shows_broken_metadata_but_disables_play_and_benchmark,
            router_mapping_owner_visible_after_switch_and_closes_that_owner,
            router_mapping_read_failure_stays_unknown_until_confirmed_empty,
            pending_coop_create_survives_remount_and_requires_explicit_stop,
            pending_room_failure_reaches_a_remounted_card,
            room_status_distinguishes_initial_unknown_vacant_and_active,
            room_host_reclaims_delegation_without_disconnecting_friends,
            benchmark_distinguishes_unavailable_worlds_and_retries_in_place,
            expanding_saved_servers_keeps_inflight_probes,
            crash_diagnosis_retries_locally_without_accepting_stale_previous_result,
            journal_warnings_are_not_empty_history_and_keep_good_rows,
        ):
            case(browser)
            print("PASS", case.__name__, flush=True)
        browser.close()
