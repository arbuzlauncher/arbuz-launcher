"""Loopback Chromium tests for profiles, worlds, server state and coexistence of LAN transports."""
import argparse
import importlib.util
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

spec=importlib.util.spec_from_file_location('smoke', Path(__file__).with_name('test-ui-smoke.py'))
smoke=importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)
FIXTURES=r"""
const fallback=window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke=async function(cmd,args){
  if (!['list_modrinth_profiles','import_modrinth_profile','pack_info','pack_configs','read_pack_config',
    'pack_config_history','pack_config_version','validate_pack_config','servers_dat_list','server_ping',
    'net_active','net_unshare','p2p_active','p2p_room','p2p_room_state','p2p_stop','p2p_notice','sync_master_options','list_worlds','analyze_logs','analyze_conflicts','log_apply_fix'].includes(cmd)) {
    return fallback(cmd,args);
  }
  window.auditCalls.push([cmd,args]);
  switch(cmd) {
  case 'net_active': return window.testLeaseClosed ? null : {profileId:'i0',host:'192.0.2.1',local:'127.0.0.1:4567',port:4567};
  case 'p2p_active': return window.fixtureRoom || null;
  case 'p2p_room': return window.fixtureRoom={hosting:true,waiting:true,code:'MOCK-ROOM',port:0,local:''};
  case 'p2p_room_state': return {players:[],admin:0,me:0};
  case 'p2p_stop': window.fixtureRoom=null; return;
  case 'net_unshare': window.testLeaseClosed=true; return;
  case 'p2p_notice':case 'log_apply_fix':return null;
  case 'sync_master_options':
    if (args.master==='i1' && window.fixtureOptions==='delayed') return new Promise((_,reject)=>{window.rejectOldOptions=reject});
    if (args.master==='i1' && !window.fixtureOptions) throw Error('fixture: cannot read existing options.txt');
    return args.master==='i1' ? {} : {gamma:'1.0'};
  case 'list_worlds':return [{name:'Recoverable fixture',dir:'fixture',mode:'Хардкор',lastPlayedMs:10,recoveryRequired:true}];
  case 'analyze_conflicts':return [];
  case 'analyze_logs':return {found:true,file:'latest.log',journal:[],findings:[{id:'sample',title:'Fixture',detail:'Manual instructions',severity:'warn',fixes:[
    {kind:'backup_world',label:'Открыть папку миров'}, {kind:'open_conflicts',label:'Проверить конфликты'},
    {kind:'check_network',label:'Проверить сеть'}, {kind:'update_driver',label:'Обновить драйвер'}, {kind:'relogin',label:'Войти заново'}]}]};
  case 'list_modrinth_profiles': return [{name:'Fixture',path:'fictional-folder',needsRuntime:true,mcVersion:'',loader:'vanilla',loaderVersion:null,mods:0}];
  case 'import_modrinth_profile': return {...profiles[0],id:'imported-fixture',name:'Imported'};
  case 'pack_info': return {name:'fixture',manifest:{name:'fixture',version:'1',author:'',description:'',summary:'',icon:null},mods:0,modsTotal:0,configs:2,sizeBytes:20,mcVersion:'1.21.1',loader:'fabric'};
  case 'pack_configs': return ['a.ini','b.ini'].map(p=>({path:'config/'+p,size:10,modId:null,modName:null}));
  case 'read_pack_config': return {path:args.path,content:'current '+args.path,size:10,hasBackup:true,binding:{gameDir:null,gameDirBinding:null}};
  case 'validate_pack_config': return {ok:true,message:'INI OK'};
  case 'pack_config_history': return [{stamp:42,size:9}];
  case 'pack_config_version': return new Promise(resolve=>{window.finishOld=()=>resolve('history of a.ini');});
  case 'servers_dat_list':
    if (window.testServerRead==='error') throw Error('fixture: unreadable servers.dat');
    if (window.testServerRead==='delayed' && args.id==='i0') return new Promise((_,reject)=>{
      window.rejectOldServerRead=()=>reject(Error('fixture: obsolete profile'));
    });
    if (window.testServerRead==='empty' || window.testServerRead==='delayed') return [];
    return Array.from({length:82},(_,i)=>({name:'Row '+i,ip:'fixture-'+i+'.invalid'}));
  case 'server_ping': if(args.ip==='fixture-4.invalid')throw Error('fixture status unavailable');
    return {online:true,version:'1.21.1',playersOnline:1,playersMax:2,motd:'Fixture MOTD',latencyMs:1};
  }
};"""
def run(browser, url):
    original=smoke.MOCK
    smoke.MOCK=original+FIXTURES
    page,errors,_=smoke.open_app(browser,url,language='ru')
    page.wait_for_function("window.auditCalls.some(c=>c[0]==='list_instances')")
    page.evaluate("async()=>{const {useStore}=await import('/src/store.ts'); window.fixtureStore=useStore;}")
    page.wait_for_function("window.fixtureStore.getState().instances.length===2")
    def view(**fields): page.evaluate("fields=>window.fixtureStore.getState().set(fields)",fields)
    view(view='installs')
    page.get_by_role('button',name='Импорт Modrinth',exact=True).click()
    page.get_by_role('button',name='Fixture',exact=False).click()
    confirm=page.get_by_role('button',name='Подтвердить импорт')
    expect(confirm).to_be_disabled()
    assert not page.evaluate("window.auditCalls.some(c=>c[0]==='import_modrinth_profile')")
    page.get_by_label('Версия Minecraft',exact=True).fill('1.21.1')
    page.get_by_label('Загрузчик',exact=True).select_option('fabric')
    page.get_by_label('Версия загрузчика',exact=True).fill('0.16.0')
    confirm.click()
    page.wait_for_function("window.auditCalls.some(([c,a])=>c==='import_modrinth_profile' && a.mcVersion==='1.21.1' && a.loader==='fabric' && a.loaderVersion==='0.16.0')")
    print('PASS: guessed Modrinth runtime requires explicit confirmation.')
    view(view='p',sel='i0',sec='p')
    page.get_by_role('button',name='a.ini',exact=False).click()
    page.get_by_role('button',name='История',exact=True).click()
    page.get_by_role('button',name='Загрузить',exact=True).click()
    page.wait_for_function('typeof window.finishOld==="function"')
    page.get_by_role('button',name='b.ini',exact=False).click()
    editor=page.locator('.pk-editor textarea')
    expect(editor).to_have_value('current config/b.ini')
    page.evaluate("async()=>{window.finishOld(); await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));}")
    expect(editor).to_have_value('current config/b.ini')
    print('PASS: delayed version of config A cannot replace config B.')
    view(sec='srv')
    expect(page.get_by_text('не удалось проверить',exact=True)).to_be_visible()
    expect(page.get_by_text('Row 79',exact=True)).to_be_visible()
    expect(page.get_by_text('Row 81',exact=True)).to_have_count(0)
    page.get_by_role('button',name='Ещё серверы').click()
    expect(page.get_by_text('Row 81',exact=True)).to_be_visible()
    page.wait_for_function("window.auditCalls.some(([c,a])=>c==='server_ping' && a.ip==='fixture-81.invalid')")
    expect(page.get_by_text('проверяю…',exact=True)).to_have_count(0)
    print('PASS: failed ping exits checking state, additional saved servers can be checked.')
    page.evaluate("window.testServerRead='error'")
    page.get_by_role('button',name='Обновить',exact=True).click()
    alert=page.get_by_role('alert').filter(has_text='Не удалось прочитать список серверов')
    expect(alert).to_be_visible()
    expect(alert).to_contain_text('fixture: unreadable servers.dat')
    empty=page.get_by_text('Серверов пока нет',exact=True)
    expect(empty).to_have_count(0)
    expect(page.get_by_text('Row 79',exact=True)).to_have_count(0)
    page.evaluate("window.testServerRead='empty'")
    alert.get_by_role('button',name='Повторить').click()
    expect(empty).to_be_visible()
    expect(alert).to_have_count(0)
    page.evaluate("window.testServerRead='delayed'")
    page.get_by_role('button',name='Обновить',exact=True).click()
    page.wait_for_function('typeof window.rejectOldServerRead==="function"')
    view(sel='i1',sec='srv')
    expect(empty).to_be_visible()
    page.evaluate('async()=>{window.rejectOldServerRead(); await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}')
    expect(empty).to_be_visible()
    expect(alert).to_have_count(0)
    print('PASS: server read error survives as an alert; retry can return a true empty list; stale failure is ignored.')
    view(view='p',sel='i0',sec='m')
    expect(page.get_by_text('Recoverable fixture')).to_be_visible()
    expect(page.get_by_role('button',name='Играть',exact=True)).to_be_disabled()
    print('PASS: recoverable world visible without quick play.')
    view(sec='bm')
    worlds=page.locator('select').filter(has=page.locator('option[value="fixture"]'))
    expect(worlds.locator('option[value="fixture"]')).to_be_disabled()
    recovered=[{'name':'World','dir':'rechecked','mode':'','lastPlayedMs':0,'recoveryRequired':False}]
    view(worlds=recovered)
    worlds=page.locator('select').filter(has=page.locator('option[value="rechecked"]'))
    worlds.select_option('rechecked')
    recovered[0]['recoveryRequired']=True
    view(worlds=recovered)
    expect(worlds).to_have_value('')
    expect(worlds.locator('option[value="rechecked"]')).to_be_disabled()
    assert not page.evaluate("window.auditCalls.some(c=>c[0]==='benchmark_start')")
    page.get_by_role('button',name='Запустить бенчмарк',exact=True).click()
    page.wait_for_function("window.auditCalls.some(([c,a])=>c==='launch_instance' && a.id==='i0' && a.world===null)")
    print('PASS: benchmark blocks a recovery-only world, clears stale selection and can still benchmark the menu.')
    view(sec='sy')
    master=page.locator('select').filter(has=page.locator('option[value="i1"]'))
    master.select_option('i1')
    opt_error=page.get_by_role('alert').filter(has_text='Не удалось прочитать options.txt')
    expect(opt_error).to_contain_text('cannot read existing options')
    page.evaluate("window.fixtureOptions='empty'")
    opt_error.get_by_role('button',name='Повторить').click()
    expect(page.get_by_text('В главном профиле пока нет ключей options.txt для синхронизации.',exact=True)).to_be_visible()
    expect(opt_error).to_have_count(0)
    master.select_option('i0')
    expect(page.get_by_text('gamma',exact=True)).to_be_visible()
    page.evaluate("window.fixtureOptions='delayed'")
    master.select_option('i1')
    page.wait_for_function("typeof window.rejectOldOptions==='function'")
    master.select_option('i0')
    page.evaluate("async()=>{window.rejectOldOptions(Error('obsolete'));await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));}")
    expect(page.get_by_text('gamma',exact=True)).to_be_visible()
    expect(opt_error).to_have_count(0)
    print('PASS: Sync retries a read error, distinguishes empty options and ignores stale errors.')
    view(sec='lg')
    expect(page.get_by_role('button',name='Проверить сеть')).to_have_count(0)
    expect(page.get_by_role('button',name='Обновить драйвер')).to_have_count(0)
    page.get_by_role('button',name='Открыть папку миров').click()
    page.wait_for_function("window.auditCalls.some(([c,a])=>c==='log_apply_fix' && a.id==='i0' && a.kind==='backup_world')")
    page.get_by_role('button',name='Проверить конфликты').click()
    page.wait_for_function("window.auditCalls.some(([c,a])=>c==='analyze_conflicts' && a.id==='i0')")
    expect(page.get_by_role('heading',name='Конфликты модов')).to_be_focused()
    print('PASS: diagnostics opens the conflict analyzer or saves and has no inert manual buttons.')
    view(view='coop',sel='i0')
    close=page.get_by_role('button',name='Закрыть доступ')
    expect(close).to_be_visible()
    page.get_by_role('button',name='Создать комнату').click()
    code=page.get_by_text('MOCK-ROOM',exact=True)
    address=page.get_by_text('192.0.2.1:4567',exact=True)
    expect(code).to_be_visible(); expect(address).to_be_visible(); expect(close).to_be_visible()
    assert not page.evaluate("window.auditCalls.some(c=>c[0]==='net_unshare')")
    close.click()
    expect(address).to_have_count(0)
    expect(code).to_be_visible()
    assert page.evaluate("window.auditCalls.filter(([c,a])=>c==='net_unshare' && a.id==='i0').length===1 && !window.auditCalls.some(c=>c[0]==='p2p_stop')")
    page.get_by_role('button',name='Остановить канал').click()
    expect(code).to_have_count(0)
    assert page.evaluate("window.auditCalls.filter(c=>c[0]==='p2p_stop').length===1")
    print('PASS: closing an active router mapping leaves its simultaneous P2P room intact.')
    view(view='p',sel='i0',sec='m')
    expect(page.get_by_text('Recoverable fixture')).to_be_visible()
    page.clock.install()
    page.evaluate('window.testLeaseClosed=false')
    view(view='coop',sel='i0')
    expect(close).to_be_visible()
    page.evaluate('window.testLeaseClosed=true')
    page.clock.fast_forward(6500)
    expect(close).to_have_count(0)
    expect(page.get_by_text('192.0.2.1:4567',exact=True)).to_have_count(0)
    print('PASS: expired UPnP lease removes share address in the open UI.')
    assert not errors,errors

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--url',type=smoke.local_url,default='http://127.0.0.1:1420')
    parser.add_argument('--chromium')
    args=parser.parse_args()
    with sync_playwright() as pw:
        browser=pw.chromium.launch(executable_path=args.chromium)
        run(browser,args.url)
        browser.close()
