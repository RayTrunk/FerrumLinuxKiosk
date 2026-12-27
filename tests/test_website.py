"""Operates the website with a real Chromium, a real server and devices made up by the test.

FLK_PICTURES=<folder> also saves pictures of all views.
"""
import base64
import io
import json
import os
import re
import shutil
import time
from pathlib import Path

import pytest

webdriver = pytest.importorskip("selenium.webdriver")
Image = pytest.importorskip("PIL.Image")
from selenium.common.exceptions import StaleElementReferenceException  # noqa: E402
from selenium.webdriver.common.by import By  # noqa: E402
from selenium.webdriver.common.keys import Keys  # noqa: E402

from test_broker import PASSWORD, Client, Server, until  # noqa: E402
from test_web import Device  # noqa: E402

PICTURES = os.getenv("FLK_PICTURES")


class FakeDevice(Client):
    """Answers like app/src/agent.rs."""

    def __init__(self, server, device_id, color, **more):
        self.id, self.color, self.commands = device_id, color, []
        self.state = {
            "online": True, "device_id": device_id, "ip": "192.168.1.50", "app_version": "0.3.0", "browser_version": "Chromium 150.0.1",
            "kiosk_service_active": True, "page_state": "ok", "display_power": "on", "display_resolution": "1920x1080", "refresh_hz": 60,
            "display_modes": ["1920x1080@60", "1920x1080@50", "1280x720@60"], "display_error": None, "settings_pin_set": False,
            "last_update": "2026-12-26T03:07:00+01:00", "cec_present": False,
        } | more  # fmt: skip
        self.settings = {
            "player_url": "https://signage.example.com/", "resolution": "auto", "rotation": 0, "display_power": "on",
            "schedule": {"dark_start": "22:00", "dark_end": "06:00", "days": []}, "display_off_method": "auto", "volume": 40, "muted": True,
            "audio_output": "auto", "local_volume_keys": False, "osk": "auto", "osk_layout": "de", "language": "en", "cookie_banner": "off", "save_passwords": True,
        }  # fmt: skip
        super().__init__(server, device_id, server.add(device_id))
        self.base = f"flk/default/{device_id}"
        self.mqtt.on_message = self.receive
        self.mqtt.subscribe([(f"{self.base}/config", 1), (f"{self.base}/cmd", 1)])
        self.report()

    def report(self):
        self.mqtt.publish(f"{self.base}/state", json.dumps(self.state | {"settings": self.settings}), 1, retain=True)

    def receive(self, _client, _data, message):
        body = json.loads(message.payload)
        if message.topic.endswith("/config"):
            self.settings |= {k: v for k, v in body.items() if k != "id"}
            offered = self.settings["resolution"] != "1280x720@60"
            ack = {"type": "config", "id": body["id"], "ok": offered, "detail": "" if offered else "The display does not offer 1280x720@60"}
        else:
            self.commands.append(body)
            ack = {"id": body["id"], "action": body["action"], "ok": True, "detail": "<b>log</b> line"}
            if body["action"] in ("display_on", "display_off"):
                self.state["display_power"] = body["action"][8:]
            if body["action"] == "screenshot":
                size = (540, 960) if self.settings["rotation"] in (90, 270) else (960, 540)
                file = io.BytesIO()
                Image.new("RGB", size, self.color).save(file, "JPEG")
                ack["image"] = base64.b64encode(file.getvalue()).decode()
        self.report()
        self.mqtt.publish(f"{self.base}/cmd/ack", json.dumps(ack), 1)


class Page:
    def __init__(self, driver):
        self.driver = driver

    def js(self, code, *values):
        return self.driver.execute_script(code, *values)

    def find(self, selector):
        return until(lambda: next(iter(self.driver.find_elements(By.CSS_SELECTOR, selector)), None))

    def click(self, selector):
        # The page may replace the element at any moment, so find and click in one step. A dialog covers the rest.
        code = """const e = document.querySelector(arguments[0]), d = document.querySelector('#ask');
            if (!e || e.disabled || (d.open && !d.contains(e))) return false; e.click(); return true"""
        until(lambda: self.js(code, selector))

    def type(self, selector, text):
        def attempt():
            try:
                field = self.find(selector)
                field.send_keys(Keys.CONTROL, "a")
                field.send_keys(text)
                return True
            except StaleElementReferenceException:
                return False

        until(attempt)

    def text(self):
        return self.js("return document.body.innerText")

    def sees(self, text):
        try:
            until(lambda: text in self.text())
        except AssertionError:
            raise AssertionError(f"{text!r} is not in {self.text()!r}") from None

    def picture(self, name):
        if PICTURES:
            time.sleep(0.4)
            self.driver.save_screenshot(f"{PICTURES}/{name}.png")

    def size(self, width, height):
        metrics = {"width": width, "height": height, "deviceScaleFactor": 1, "mobile": width < 700}
        self.driver.execute_cdp_cmd("Emulation.setDeviceMetricsOverride", metrics)


@pytest.fixture(scope="module")
def server(tmp_path_factory):
    os.environ["FLK_WEB_TLS"] = "false"
    try:
        server = Server(tmp_path_factory.mktemp("website"), "http")
    finally:
        del os.environ["FLK_WEB_TLS"]
    yield server
    server.stop()


@pytest.fixture(scope="module")
def page(server):
    options = webdriver.ChromeOptions()
    for argument in ("--headless=new", "--no-sandbox", "--disable-dev-shm-usage", "--lang=de", "--force-prefers-reduced-motion"):
        options.add_argument(argument)
    options.add_experimental_option("prefs", {"intl.accept_languages": "de"})
    options.set_capability("goog:loggingPrefs", {"browser": "ALL"})
    driver = webdriver.Chrome(options, webdriver.ChromeService(shutil.which("chromedriver")))
    page = Page(driver)
    page.size(1440, 960)
    driver.get(f"http://localhost:{server.web}/")
    yield page
    driver.quit()


@pytest.fixture(scope="module")
def devices(server, page):
    """Signs in on the website, then adds two devices."""
    page.sees("Set a password")  # English is the default, also in a German browser
    page.js("localStorage.setItem('lang', 'de'); location.reload()")
    page.sees("Passwort festlegen")
    page.picture("5-start")
    page.type("#p1", "kurz")
    page.click(".form .main")
    page.sees("Das Passwort ist zu kurz.")
    page.type("#p1", PASSWORD)
    page.type("#p2", PASSWORD + "x")
    page.click(".form .main")
    page.sees("Die beiden Passwörter sind verschieden.")
    page.type("#p2", PASSWORD)
    page.click(".form .main")
    page.sees("Noch kein Gerät")
    assert server.http.post("/api/v1/session", json={"password": PASSWORD}).status_code == 200
    # The secure cookie does not leave a program over HTTP, unlike a browser on localhost.
    server.http.headers["Cookie"] = f"__Host-flk={next(c.value for c in server.http.cookies.jar)}"
    found = [FakeDevice(server, "FLK-A1B2C3", "#14532D"), FakeDevice(server, "FLK-4D5E6F", "#1E3A5F")]
    page.sees("2 Geräte")
    yield found
    for device in found:
        device.mqtt.loop_stop()


def open_tab(page, device, tab):
    page.js("location.hash = arguments[0]", f"device/{device.id}/{tab}")
    until(lambda: page.js("return document.querySelector('[data-tab=' + arguments[0] + ']')?.ariaSelected", tab) == "true")


def test_a_device_appears_and_gets_a_name(server, page, devices):
    page.click("header [data-go=add]")
    code = until(lambda: re.search(r"(\d{3}) (\d{3})\n", page.text()))
    page.picture("4-hinzufuegen")
    assert "".join(code.groups()) == server.http.get("/api/v1/pairing").json()["code"]
    device = Device(server.http, "".join(code.groups()), "FLK-70819A")
    assert device.open(device.finish())["password"]
    page.sees("Verbunden. Gib dem Gerät jetzt einen Namen.")
    page.sees("War noch nie verbunden")
    page.type("#name", '<img src=x onerror="window.hacked=1">')
    page.click("[data-do=rename]")
    page.sees("Name gespeichert.")
    page.click(".crumb")
    page.sees("<img src=x onerror=")
    assert page.js("return window.hacked") is None
    open_tab(page, type("D", (), {"id": "FLK-70819A"}), "device")
    page.click("[data-do=remove]")
    page.click("#ask .main")
    page.sees("2 Geräte")


def test_pictures_arrive_on_the_wall(page, devices):
    page.js("location.hash = ''")
    until(lambda: page.js("return [...document.querySelectorAll('.wall img')].filter(i => i.naturalWidth === 960).length") == 2, 12)
    page.sees("Alles in Ordnung")


def test_every_setting_reaches_the_device(page, devices):
    device = devices[0]
    applied = "Gespeichert, das Gerät hat es übernommen."

    def done(key, value):
        until(lambda: device.settings[key] == value)
        page.sees(applied)

    open_tab(page, device, "display")
    page.click("[data-key=rotation] [data-seg='90']")
    assert page.find(".look .screen").get_attribute("class").split()[1] == "tall", "the preview turns at once"
    done("rotation", 90)
    until(lambda: page.js("return document.querySelector('.look img')?.naturalHeight") == 960)
    page.click("[data-sw=dark]")
    done("display_power", "schedule")
    page.click("[data-day='5']")
    until(lambda: device.settings["schedule"]["days"] == [0, 1, 2, 3, 4, 6])
    page.click("[data-day='6']")
    until(lambda: device.settings["schedule"]["days"] == [0, 1, 2, 3, 4])
    page.js("const e = document.querySelector('[data-time=dark_start]'); e.value = '20:30'; e.dispatchEvent(new Event('change', {bubbles: true}))")
    until(lambda: device.settings["schedule"]["dark_start"] == "20:30")
    page.click("[data-key=display_off_method] [data-seg=black]")
    done("display_off_method", "black")
    page.picture("2-geraet")
    select = "const e = document.querySelector('[data-sel=resolution]'); e.value = arguments[0]; e.dispatchEvent(new Event('change', {bubbles: true}))"
    page.js(select, "1920x1080@50")
    done("resolution", "1920x1080@50")
    page.js(select, "1280x720@60")
    page.sees("Der Bildschirm bietet diese Auflösung nicht an.")
    page.js(select, "auto")
    done("resolution", "auto")

    open_tab(page, device, "sound")
    page.click("[data-sw=sound]")
    done("muted", False)
    page.js("const e = document.querySelector('input[type=range]'); e.value = 25; e.dispatchEvent(new Event('change', {bubbles: true}))")
    done("volume", 25)
    page.click("[data-key=audio_output] [data-seg=analog]")
    done("audio_output", "analog")
    page.click("[data-sw=local_volume_keys]")
    done("local_volume_keys", True)

    open_tab(page, device, "keyboard")
    page.click("[data-key=osk] [data-seg=on]")
    done("osk", "on")
    page.click("[data-key=osk_layout] [data-seg=en]")
    done("osk_layout", "en")

    open_tab(page, device, "device")
    page.click("[data-key=language] [data-seg=de]")
    done("language", "de")

    open_tab(page, device, "page")
    page.click("[data-sw=save_passwords]")
    done("save_passwords", False)
    page.click("[data-key=cookie_banner] [data-seg=reject]")
    done("cookie_banner", "reject")
    page.sees("Lehnt alles ab, was nicht nötig ist.")
    page.type("#url", "file:///etc/passwd")
    page.click("[data-do=open]")
    page.sees("Diese Adresse ist nicht gültig.")
    page.type("#url", "menu.example.com/today" + Keys.ENTER)
    done("player_url", "https://menu.example.com/today")


def test_every_command_reaches_the_device(page, devices):
    device = devices[0]
    last = lambda: [c for c in device.commands if c["action"] != "screenshot"][-1]
    open_tab(page, device, "page")
    page.click("[data-do=reload]")
    page.sees("Die Seite wurde neu geladen.")
    page.click("[data-do=identify]")
    page.sees("Kennung und IP-Adresse stehen 30 Sekunden auf dem Bildschirm.")
    page.click("[data-do=off]")
    page.sees("Bildschirm ist aus")
    page.click("[data-do=on]")
    page.sees("Der Bildschirm ist an.")
    before = page.find(".shot span").text
    time.sleep(1.1)
    page.click("[data-do=shot]")
    page.sees("Neues Bild ist da.")
    assert before.startswith("Bild von heute")

    page.click("[data-do=restart]")
    page.sees("neu starten?")
    page.click("#ask [data-x]")
    assert last()["action"] == "display_on", "cancelled"
    page.click("[data-do=restart]")
    page.click("#ask .main")
    until(lambda: last()["action"] == "reboot")

    open_tab(page, device, "device")
    page.click("[data-do=update]")
    page.click("#ask .main")
    until(lambda: last()["action"] == "update_now")
    page.click("[data-do=pin]")
    page.type("#v", "12")
    page.click("#ask .main")
    page.sees("Die PIN muss aus 4 bis 8 Ziffern bestehen.")
    page.type("#v", "0815")
    page.click("#ask .main")
    until(lambda: last().get("pin") == "0815")
    page.sees("PIN festgelegt.")
    page.click("[data-do=log]")
    page.sees("<b>log</b> line")
    page.click("#ask .main")
    page.type("#name", "Eingang")
    page.click("[data-do=rename]")
    page.sees("Name gespeichert.")


def test_an_update_that_was_taken_back_is_shown(page, devices):
    device = devices[0]
    open_tab(page, device, "device")
    page.js("document.activeElement.blur()")  # the page does not change while somebody types a name
    device.state["last_rollback"] = {"part": "browser", "version": "150.0<img src=x onerror='window.hacked=1'>", "at": "2026-12-26T03:07:00Z"}
    device.report()
    page.sees("Zurückgenommenes Update")
    page.sees("Chromium 150.0<img")
    assert page.js("return window.hacked") is None
    for nonsense in ("x", {"at": "never"}, {"at": None}, None):
        device.state["last_rollback"] = nonsense
        device.report()
        until(lambda: "Zurückgenommenes Update" not in page.text())


def test_an_offline_device_says_so_and_catches_up(page, devices):
    device = devices[1]
    open_tab(page, device, "sound")
    device.state["online"] = False
    device.report()
    page.sees("Offline seit heute")
    assert page.js("return document.querySelector('[data-do=restart]').disabled")
    device.mqtt.unsubscribe(f"{device.base}/config")
    page.click("[data-sw=sound]")
    page.sees("Gespeichert. Das Gerät übernimmt es, sobald es verbunden ist.")
    page.js("location.hash = ''")
    page.sees("1 braucht Aufmerksamkeit")
    page.click("[data-only=bad]")
    until(lambda: page.js("return document.querySelectorAll('.wall li').length") == 1)
    page.picture("1-probleme")
    page.click("[data-only=all]")
    device.mqtt.subscribe(f"{device.base}/config", 1)
    until(lambda: device.settings["muted"] is False)
    device.state["online"] = True
    device.report()
    page.sees("Alles in Ordnung")


def test_search_and_several_devices_at_once(page, devices):
    page.js("location.hash = ''")
    page.type("#search", "eing")
    until(lambda: page.js("return document.querySelectorAll('.wall li').length") == 1)
    page.type("#search", "xyz")
    page.sees("Kein Gerät passt dazu.")
    page.click("[data-do=clear]")
    page.picture("1-uebersicht")
    page.click("[data-pick=FLK-A1B2C3]")
    page.click("[data-pick=FLK-4D5E6F]")
    page.sees("2 ausgewählt")
    page.picture("3-auswahl")
    page.click("[data-do=all-off]")
    until(lambda: all(d.state["display_power"] == "off" for d in devices))
    page.sees("Bildschirm aus: Eingang, FLK-4D5E6F.")
    page.click("[data-do=all-on]")
    until(lambda: all(d.state["display_power"] == "on" for d in devices))
    page.click("[data-do=all-mute]")
    until(lambda: all(d.settings["muted"] for d in devices))
    change = "const e = document.querySelector('#which'); e.value = arguments[0]; e.dispatchEvent(new Event('change'))"
    page.click("[data-do=all-set]")
    page.type("#v", "nonsense://x")
    page.click("#ask .main")
    page.sees("Diese Adresse ist nicht gültig.")
    page.js(change, "volume")
    page.type("#v", "15")
    page.click("#ask .main")
    until(lambda: all(d.settings["volume"] == 15 and not d.settings["muted"] for d in devices))
    page.click("[data-do=all-set]")
    page.js(change, "cookie_banner")
    page.js("document.querySelector('#v').value = 'accept'")
    page.click("#ask .main")
    until(lambda: all(d.settings["cookie_banner"] == "accept" for d in devices))
    page.click("[data-do=none]")
    until(lambda: "ausgewählt" not in page.text())


def test_no_view_is_too_wide_and_every_control_is_large_enough(page, devices):
    small = """return [...document.querySelectorAll('button:not(.screen), input:not([type=range]):not(.pick), select')]
        .map(e => [e.textContent || e.id, e.getBoundingClientRect().height]).filter(([, h]) => h && h < 43.5)"""
    views = ["", "add", "account", *(f"device/{devices[0].id}/{tab}" for tab in ("page", "display", "sound", "keyboard", "device"))]
    try:
        for width in (360, 768, 1440):
            page.size(width, 800)
            for theme in ("dark", "light"):
                for view in views:
                    page.js("localStorage.setItem('theme', arguments[1]); location.hash = '#x'; location.hash = arguments[0]", view, theme)
                    until(lambda: page.js("return document.querySelector('main h1') !== null"))
                    assert page.js("return document.documentElement.scrollWidth") <= width, (view, width)
                    assert page.js(small) == [], (view, width)
                    if (width, theme) == (360, "dark"):
                        page.picture("7-handy-" + (view.replace("/", "-") or "start"))
                    if (width, theme, view) == (1440, "light", ""):
                        page.picture("6-hell")
    finally:
        page.js("localStorage.setItem('theme', 'dark')")
        page.size(1440, 960)


def test_the_account(server, page, devices):
    page.js("location.hash = 'account'")
    page.click("[data-lang=en]")
    page.sees("Change password")
    page.click("[data-lang=de]")
    page.click("[data-do=password]")
    page.type("#old", "wrong password")
    for field in ("#p1", "#p2"):
        page.type(field, PASSWORD + "2")
    page.click("#ask .main")
    page.sees("Das Passwort ist falsch.")
    page.type("#old", PASSWORD)
    page.click("#ask .main")
    page.sees("Das Passwort ist geändert.")
    page.click("[data-do=logout]")
    page.sees("Anmelden")
    page.type("#p1", PASSWORD)
    page.click(".form .main")
    page.sees("Das Passwort ist falsch.")
    page.type("#p1", PASSWORD + "2")
    page.click(".form .main")
    page.sees("Konto")


def test_keyboard_only(page, devices):
    open_tab(page, devices[0], "page")
    page.js("document.querySelector('[data-tab=page]').focus()")
    page.driver.switch_to.active_element.send_keys(Keys.ARROW_RIGHT)
    until(lambda: page.js("return document.activeElement.dataset.tab") == "display")
    page.driver.switch_to.active_element.send_keys(Keys.TAB)
    assert page.js("return document.activeElement.dataset.seg") == "0"
    assert page.js("return getComputedStyle(document.activeElement).outlineStyle") == "solid"
    # The regular update of the page keeps the focus.
    page.js("window.old = document.querySelector('main'); shown = ''")
    until(lambda: page.js("return window.old !== document.querySelector('main')"))
    assert page.js("return document.activeElement.dataset.seg") == "0"
    page.js("document.querySelector('[data-do=restart]').focus()")
    page.driver.switch_to.active_element.send_keys(Keys.ENTER)
    until(lambda: page.js("return document.querySelector('#ask').open"))
    page.driver.switch_to.active_element.send_keys(Keys.ESCAPE)
    until(lambda: not page.js("return document.querySelector('#ask').open"))


def test_an_update_of_the_page_does_not_disturb_typing(page, devices):
    open_tab(page, devices[0], "device")
    page.type("#name", "Eing" + Keys.ARROW_LEFT)
    page.js("shown = ''; draw('[data-do=log]')")
    page.driver.switch_to.active_element.send_keys("x")
    assert page.js("return document.querySelector('#name').value") == "Einxg"


def test_a_manipulated_device_cannot_change_the_page(page, devices):
    """Without the checks of the server, so that the page has to defend itself."""
    evil = "x\"><meta http-equiv=refresh content='0;url=/web/mark.svg'><x-evil>'"
    code = """const evil = arguments[0], real = devices[0], texts = o => Object.fromEntries(Object.keys(o).map(k => [k, evil]));
        const state = { ...texts(real.state), online: true, display_modes: [evil], schedule: texts(DEFAULTS.schedule), settings: { ...texts(DEFAULTS), schedule: { ...texts(DEFAULTS.schedule), days: [evil] } } };
        const found = [], look = name => { shown = ''; draw(); if (document.querySelector('x-evil')) found.push(name); };
        for (const online of [true, false]) for (const power of ['schedule', evil]) {
            const d = { ...real, pending: {}, state: { ...state, online, settings: { ...state.settings, display_power: power } } };
            devices = [d]; view = 'wall'; cur = null; look('wall');
            view = 'device'; cur = d; for (tab of Object.keys(TABS)) look(tab);
        }
        note = evil; pairing = null; for (view of ['add', 'account']) look(view);
        note = ''; return found"""
    open_tab(page, devices[0], "page")
    assert page.js(code, evil) == []
    time.sleep(1)
    assert page.js("return location.pathname") == "/", "the page was led away"
    page.js("location.reload()")
    page.sees("Seite neu laden")


def test_an_outage_is_shown(server, page, devices):
    page.js("location.hash = ''")
    server.stop()
    page.sees("Der Server antwortet nicht. Die Anzeige ist nicht mehr aktuell.")
    os.environ["FLK_WEB_TLS"] = "false"
    try:
        server.start()
    finally:
        del os.environ["FLK_WEB_TLS"]
    until(lambda: "antwortet nicht" not in page.text())


def test_the_browser_has_nothing_to_complain_about(page):
    expected = ("401", "403", "404", "422", "502", "ERR_CONNECTION", "Failed to fetch")
    log = [e["message"] for e in page.driver.get_log("browser") if e["level"] == "SEVERE"]
    assert [m for m in log if not any(x in m for x in expected)] == []
