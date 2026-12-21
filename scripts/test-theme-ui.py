"""Built-in launcher themes and per-profile Home appearance, production Chromium.

Run after pnpm build. FRONTEND_CHROMIUM may point at a provisioned Chromium.
Optionally pass --screenshots DIR to capture the real build with offline fixture data.
"""
import argparse
import os
import runpy
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

base = runpy.run_path(str(Path(__file__).with_name("test-frontend-ipc.py")))
PRESETS = [
    ('Арбузный лёд', 'melon-ice', 'rgb(253, 149, 135)'),
    ('Край', 'the-end', 'rgb(202, 187, 240)'),
    ('У костра', 'campfire', 'rgb(240, 181, 117)'),
]
FIXTURE = r"""
const red='af01af01af01af01af01af01af01af01';
const blue='be02be02be02be02be02be02be02be02';
const read = __TAURI_INTERNALS__.invoke;
const defaults = read('get_config');
const custom = {bg:'#28333b',pri:'#7dd1e7',sidebar:285,fontScale:1.04};
const disk = () => JSON.parse(localStorage.getItem('themeFixture') ?? '{}');
h.get_config = async()=>({...await defaults,experimentalThemes:false,homeProfiles:{},custom,
  activeAccount:'local-demo',checkLauncherUpdates:false,...disk()});
h.set_config = ({cfg,fields})=>{
  const next = disk();
  for (const field of fields) next[field]=cfg[field];
  localStorage.setItem('themeFixture',JSON.stringify(next));
};
h.list_instances=()=>([
  {...profile(red,'Тихая долина'),mcVersion:'1.21.1',loader:'fabric',iconPreset:'grass'},
  {...profile(blue,'Северная тропа'),mcVersion:'1.21.11',iconPreset:'stone-bricks'},
]);
h.list_accounts=()=>[{id:'local-demo',name:'Alex',kind:'offline',note:''}];
h.account_skin=()=>null;
h.search_catalog=({args})=>({total:4,hits:[
  ['Северный край', 'Холодные биомы, длинные ночи и дорога через тайгу.', 'adventure', 47000],
  ['Медные механизмы', 'Мастерская с шестернями, транспортом и автоматикой.', 'technology', 29300],
  ['Зелёные острова', 'Небольшая сборка для стройки и спокойного выживания.', 'fabric', 14500],
  ['Долгая ночь', 'В мире, где темнеет быстро, свет нужно беречь.', 'adventure', 8200],
].map(([title,description,kind,downloads],i)=>({id:'local-fixture-'+i,title,description,downloads,
   kind:'pk',source:args.source,author:'Fixture',loaders:[i===1?'forge':'fabric'],
   categories:[kind],versions:['1.21.1'],iconUrl:null,installed:false}))});
"""


def button(root, name):
    return root.get_by_role('button', name=name, exact=True)


def sidebar(page, name):
    button(page.locator('#sb'), name).click()


def mount(browser, size=None, fixture=''):
    p = browser.new_page(viewport=size or {'width': 1440, 'height': 850}, reduced_motion='reduce')
    p.set_default_timeout(10000)
    p.route('**/*', base['local_assets'])
    p.add_init_script(base['SETUP'] + FIXTURE + fixture)
    p.goto(base['URL'])
    expect(p.locator('.bottom-cur')).to_contain_text('Тихая долина')
    return p


def choose(page, theme):
    sidebar(page, 'Настройки')
    page.locator('.theme-sum').click()
    choice = page.locator('.tcard').filter(has=page.get_by_text(theme, exact=True))
    expect(choice).to_have_count(1)
    choice.focus()
    choice.press('Enter')
    if theme != 'Своя':
        expect(page.locator('.theme-sum')).to_be_focused()


def play_color(p):
    return p.locator('.bottom-play').evaluate('el => getComputedStyle(el).backgroundColor')


def await_home(p):
    expect(p.locator('.pack-card')).to_have_count(4)
    if p.locator('.home-hero-feature').count():
        expect(p.locator('.pack-badge').first).to_be_visible()
        assert p.locator('.pack-cover').first.evaluate('el => el.offsetWidth > 100')
    p.wait_for_function("""() => {const e=document.querySelector('.home-hero-image');
        return e && e.complete && e.naturalWidth > 0;}""")
    p.evaluate('document.fonts.ready')


def assert_no_clip(p):
    assert p.locator('.home-head').evaluate('el => el.scrollWidth <= el.clientWidth + 1')
    assert p.locator('.home-hero-content').evaluate('el => el.scrollWidth <= el.clientWidth + 1')
    expect(p.locator('.bottom-play')).to_be_in_viewport()
    expect(p.locator('.home-edit-button')).to_be_in_viewport()


def builtins(browser, screenshots):
    p = mount(browser)
    errors = []
    p.on('pageerror', lambda error: errors.append(str(error)))
    for title, token, color in PRESETS:
        choose(p, title)
        expect(p.locator('#win')).to_have_attribute('data-style', token)
        p.wait_for_function('token=>JSON.parse(localStorage.themeFixture).style===token', arg=token)
        assert p.evaluate("JSON.parse(localStorage.themeFixture).experimentalThemes ?? false") is False
        sidebar(p, 'Главная')
        await_home(p)
        expect(p.get_by_role('heading', name='Тихая долина')).to_be_visible()
        expect(p.locator('.home-hero-theme')).to_have_text(title)
        assert play_color(p) == color
        assert_no_clip(p)
        if screenshots:
            p.screenshot(path=screenshots / f'Arbuz-RC3-{token}.png', animations='disabled')
        p.reload()
        expect(p.locator('#win')).to_have_attribute('data-style', token)
        await_home(p)
        assert play_color(p) == color
    assert not errors, errors
    p.close()

    p = mount(browser, {'width': 960, 'height': 600})
    for title, token, color in PRESETS:
        choose(p, title)
        sidebar(p, 'Главная')
        await_home(p)
        assert_no_clip(p)
    p.close()
    print('PASS: all three built-in themes can be selected by keyboard and survive restart without experimental themes; desktop and compact layouts.')


def profile_customizer(browser):
    p = mount(browser)
    choose(p, 'Арбузный лёд')
    sidebar(p, 'Главная')
    await_home(p)
    edit = button(p, 'Оформление профиля')
    edit.click()
    chooser = p.get_by_role('form', name='Оформление профиля')
    expect(chooser).to_be_visible()
    button(chooser, 'Край').click()
    button(chooser, '#88bded').click()
    button(chooser, 'Сохранить').click()
    expect(chooser).to_have_count(0)
    expect(edit).to_be_focused()
    expect(p.locator('.home-hero-feature')).to_have_attribute('data-home-cover', 'the-end')
    assert play_color(p) == 'rgb(136, 189, 237)'
    p.locator('.bottom-cur').click()
    p.locator('.bottom-pick').get_by_text('Северная тропа', exact=True).click()
    expect(p.get_by_role('heading', name='Северная тропа')).to_be_visible()
    assert p.locator('.home-hero-feature').get_attribute('data-home-cover') is None
    assert play_color(p) == 'rgb(253, 149, 135)'
    p.locator('.bottom-cur').click()
    p.locator('.bottom-pick').get_by_text('Тихая долина', exact=True).click()
    expect(p.locator('.home-hero-feature')).to_have_attribute('data-home-cover', 'the-end')
    sidebar(p, 'Каталог')
    expect(p.locator('.home-hero-feature')).to_have_count(0)
    assert play_color(p) == 'rgb(253, 149, 135)'
    sidebar(p, 'Настройки')
    assert play_color(p) == 'rgb(253, 149, 135)'
    p.reload()
    expect(p.locator('.home-hero-feature')).to_have_attribute('data-home-cover', 'the-end')
    assert play_color(p) == 'rgb(136, 189, 237)'

    edit.click()
    button(chooser, 'По умолчанию').click()
    button(chooser, 'Как в теме').click()
    button(chooser, 'Сохранить').click()
    expect(chooser).to_have_count(0)
    p.reload()
    expect(p.locator('.home-hero-feature')).to_be_visible()
    assert p.locator('.home-hero-feature').get_attribute('data-home-cover') is None
    assert play_color(p) == 'rgb(253, 149, 135)'
    assert p.evaluate('Object.keys(JSON.parse(localStorage.themeFixture).homeProfiles).length') == 0
    p.close()
    print('PASS: cover/accent persists independently per profile, stays on Home, and can be reset.')


def keep_custom(browser):
    p = mount(browser, fixture="""
      const get = h.get_config;
      h.get_config = async()=>({...(await get()),experimentalThemes:true});
    """)
    choose(p, 'Арбузный лёд')
    assert p.evaluate("!Object.hasOwn(JSON.parse(localStorage.themeFixture), 'custom')")
    choose(p, 'Своя')
    expect(p.locator('#win')).to_have_attribute('data-custom', '1')
    expect(p.locator('.te-mod')).to_be_visible()
    assert p.locator('#win').evaluate("el=>el.style.getPropertyValue('--bg')") == '#28333b'
    assert p.locator('#sb').evaluate("el=>el.offsetWidth") == 285
    p.close()
    print('PASS: switching to a built-in theme does not overwrite the saved custom palette/metrics.')


def saving_errors(browser):
    p = mount(browser)
    choose(p, 'Арбузный лёд')
    sidebar(p, 'Главная')
    p.evaluate("""() => { const save=h.set_config; h.set_config=async args=>{
        if(!window.allowSave && args.fields.includes('homeProfiles')) throw Error('Fixture: no space');
        return save(args);
    }; }""")
    button(p, 'Оформление профиля').click()
    chooser = p.get_by_role('form', name='Оформление профиля')
    button(chooser, 'Край').click()
    button(chooser, 'Сохранить').click()
    expect(chooser.get_by_role('alert')).to_contain_text('Fixture: no space')
    expect(button(chooser, 'Край')).to_have_attribute('aria-pressed', 'true')
    p.evaluate('window.allowSave=true')
    button(chooser, 'Сохранить').click()
    expect(chooser).to_have_count(0)
    p.reload()
    expect(p.locator('.home-hero-feature')).to_have_attribute('data-home-cover', 'the-end')
    p.close()
    print('PASS: a failed appearance save keeps the editor and draft available for retry.')


def cancelled_failed_save_is_not_replayed(browser):
    p = mount(browser, fixture="""
      const before=h.get_config;
      h.get_config=async()=>({...await before(),style:'melon-ice',
        homeProfiles:{[red]:{cover:'caves',accent:'#e9a1ca'},[blue]:{cover:'campfire'}},...disk()});
      const write=h.set_config;
      h.set_config=async args=>{
        if (!window.diskReady && args.fields.includes('homeProfiles')) throw Error('Fixture: appearance volume unavailable');
        return write(args);
      };
    """)
    hero = p.locator('.home-hero-feature')
    edit = button(p, 'Оформление профиля')
    form = p.get_by_role('form', name='Оформление профиля')
    expect(hero).to_have_attribute('data-home-cover', 'caves')
    edit.click()
    button(form, 'Край').click()
    button(form, '#88bded').click()
    button(form, 'Сохранить').click()
    expect(form.get_by_role('alert')).to_contain_text('appearance volume unavailable')
    expect(button(form, 'Край')).to_have_attribute('aria-pressed', 'true')
    expect(hero).to_have_attribute('data-home-cover', 'caves')
    assert play_color(p) == 'rgb(233, 161, 202)'
    button(form, 'Отмена').click()
    expect(edit).to_be_focused()
    p.evaluate('window.diskReady=true')
    sidebar(p, 'Настройки')
    p.get_by_role('switch', name='Дополнительные темы', exact=True).click()
    p.wait_for_function('JSON.parse(localStorage.themeFixture).experimentalThemes===true')
    assert p.evaluate("!Object.hasOwn(JSON.parse(localStorage.themeFixture), 'homeProfiles')")
    assert p.evaluate("calls.filter(([name,p])=>name==='set_config' && p.fields.includes('homeProfiles')).length") == 1
    p.reload()
    expect(hero).to_have_attribute('data-home-cover', 'caves')
    assert play_color(p) == 'rgb(233, 161, 202)'
    p.locator('.bottom-cur').click()
    p.locator('.bottom-pick').get_by_text('Северная тропа', exact=True).click()
    expect(hero).to_have_attribute('data-home-cover', 'campfire')
    p.close()
    print('PASS: Cancel after a failed appearance save never publishes or later replays the draft; prior and other profile appearances remain.')


def save_locks_and_recovers_independent_edits(browser):
    p = mount(browser, fixture="""
      const before=h.get_config;
      h.get_config=async()=>({...await before(),style:'melon-ice',
        homeProfiles:{[red]:{cover:'caves'},[blue]:{cover:'campfire'}},...disk()});
      const write=h.set_config;
      h.set_config=async args=>{
        if(!window.firstAppearance && args.fields.includes('homeProfiles')){
          window.firstAppearance=true;
          return new Promise((resolve,reject)=>window.rejectAppearance=()=>reject(Error('Fixture: A rejected')));
        }
        return write(args);
      };
    """)
    edit = button(p, 'Оформление профиля')
    form = p.get_by_role('form', name='Оформление профиля')
    hero = p.locator('.home-hero-feature')
    edit.click()
    button(form, 'Край').click()
    button(form, 'Сохранить').click()
    p.wait_for_function('typeof window.rejectAppearance==="function"')
    expect(hero).to_have_attribute('data-home-cover', 'caves')
    sidebar(p, 'Настройки')
    p.get_by_role('switch', name='Дополнительные темы', exact=True).click()
    sidebar(p, 'Главная')
    p.locator('.bottom-cur').click()
    p.locator('.bottom-pick').get_by_text('Северная тропа', exact=True).click()
    edit.click()
    button(form, 'Арбузный лёд').click()
    button(form, 'Сохранить').click()
    expect(button(form, 'Сохранить')).to_be_disabled()
    expect(hero).to_have_attribute('data-home-cover', 'campfire')
    assert p.evaluate("localStorage.getItem('themeFixture')") is None
    p.evaluate('window.rejectAppearance()')
    expect(form).to_have_count(0)
    expect(hero).to_have_attribute('data-home-cover', 'melon-ice')
    p.wait_for_function("""() => {
      const cfg=JSON.parse(localStorage.themeFixture);
      return cfg.experimentalThemes === true &&
        cfg.homeProfiles['af01af01af01af01af01af01af01af01']?.cover === 'caves' &&
        cfg.homeProfiles['be02be02be02be02be02be02be02be02']?.cover === 'melon-ice';
    }""")
    p.close()
    print('PASS: a rejected in-flight profile edit does not block or leak into a later unrelated setting and second profile save.')


def missing_global_cover_uses_shared_fallback(browser):
    import re
    p = mount(browser, fixture="""
      const before=h.get_config;
      h.get_config=async()=>({...await before(),style:'the-end',homeWallpaper:'unavailable.png'});
      const list=h.list_instances;
      h.list_instances=()=>list().map((p,i)=>i?p:{...p,
        wallpaper:window.noLegacyWallpaper?null:'wallpaper_minecraft_buzzybees_1920x1080'});
      window.__TAURI_INTERNALS__.convertFileSrc=()=>'http://arbuz.test/mock/unavailable.png';
    """)
    img = p.locator('.home-hero-image')
    bees = re.compile('wallpaper_minecraft_buzzybees_1920x1080')
    expect(img).to_have_attribute('src', bees)
    assert img.evaluate("el=>el.decode().then(()=>el.naturalWidth>0)")
    button(p, 'Оформление профиля').click()
    form = p.get_by_role('form', name='Оформление профиля')
    default = button(form, 'По умолчанию')
    thumbnail = default.locator('img')
    default.scroll_into_view_if_needed()
    expect(thumbnail).to_have_attribute('src', bees)
    assert thumbnail.evaluate("el=>el.decode().then(()=>el.naturalWidth>0)")
    p.add_init_script('window.noLegacyWallpaper=true')
    p.reload()
    p.wait_for_function("""() => {
      const img=document.querySelector('.home-hero-image');
      return img?.complete && img.naturalWidth>0;
    }""")
    assert img.get_attribute('src') != 'http://arbuz.test/mock/unavailable.png'
    button(p, 'Оформление профиля').click()
    default.scroll_into_view_if_needed()
    expect(thumbnail).to_have_attribute('src', img.get_attribute('src'))
    assert thumbnail.evaluate("el=>el.decode().then(()=>el.naturalWidth>0)")
    p.close()
    print('PASS: unreadable global wallpaper falls through to the valid legacy artwork and then the theme, in both Home and Default preview.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get('FRONTEND_CHROMIUM'),
                                     args=['--no-sandbox', '--disable-dev-shm-usage'])
        builtins(browser, args.screenshots)
        profile_customizer(browser)
        keep_custom(browser)
        saving_errors(browser)
        cancelled_failed_save_is_not_replayed(browser)
        save_locks_and_recovers_independent_edits(browser)
        missing_global_cover_uses_shared_fallback(browser)
        browser.close()


if __name__ == '__main__':
    main()
