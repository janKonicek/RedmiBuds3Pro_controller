// SPDX-License-Identifier: AGPL-3.0-or-later
// Redmi Buds 3 Pro in GNOME Quick Settings. All Bluetooth work is done by the
// redmibudsd helper (D-Bus activated); this extension only shows its state
// and forwards clicks.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {QuickMenuToggle, SystemIndicator} from 'resource:///org/gnome/shell/ui/quickSettings.js';

const BUS_NAME = 'io.github.janKonicek.RedmiBuds';
const OBJECT_PATH = '/io/github/janKonicek/RedmiBuds';
const IFACE = BUS_NAME;
const ICON = 'audio-headphones-symbolic';
const DEVICE = 'Redmi Buds 3 Pro';
/** Re-read on opening Quick Settings only if the last read is older than this. */
const STALE_SECONDS = 60;

const CS = GLib.get_language_names().some(l => l.startsWith('cs'));
const t = (cs, en) => (CS ? cs : en);

const MODES = [
    ['off', t('Vypnuto', 'Off')],
    ['anc', t('Potlačení hluku', 'Noise cancelling')],
    ['transparency', t('Průchodnost', 'Transparency')],
];
const modeLabel = m => MODES.find(([k]) => k === m)?.[1] ?? '';

function batteryText(st, short) {
    const parts = [];
    for (const [key, s, l] of [
        ['left', 'L', t('Levé', 'Left')],
        ['right', t('P', 'R'), t('Pravé', 'Right')],
        ['case', '▣', t('Pouzdro', 'Case')],
    ]) {
        const level = st[`battery-${key}`];
        // The tile subtitle is narrow: earbuds only, the case is in the menu.
        if (level === undefined || level < 0 || (short && key === 'case'))
            continue;
        const charging = st[`charging-${key}`] ? ' ⚡' : '';
        parts.push(`${short ? s : l} ${level} %${charging}`);
    }
    return parts.join(short ? ' · ' : '    ');
}

const BudsToggle = GObject.registerClass(
class BudsToggle extends QuickMenuToggle {
    _init() {
        super._init({title: t('Sluchátka', 'Earbuds'), iconName: ICON, toggleMode: false, visible: false});
        this._state = {};
        this._lastMode = 'anc';
        this._cancellable = new Gio.Cancellable();

        this.menu.setHeader(ICON, DEVICE, '');
        this._battery = new PopupMenu.PopupMenuItem('', {reactive: false});
        this.menu.addMenuItem(this._battery);
        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        this._modeItems = {};
        for (const [mode, label] of MODES) {
            const item = new PopupMenu.PopupMenuItem(label);
            item.connect('activate', () => this._setAnc(mode));
            this.menu.addMenuItem(item);
            this._modeItems[mode] = item;
        }

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        this._wear = new PopupMenu.PopupSwitchMenuItem(t('Detekce nošení', 'Wear detection'), false);
        this._wear.connect('toggled', (_item, on) => this._call('SetWearDetection', new GLib.Variant('(b)', [on])));
        this.menu.addMenuItem(this._wear);

        this._status = new PopupMenu.PopupMenuItem('', {reactive: false});
        this.menu.addMenuItem(this._status);

        // Main button: noise control off <-> last used mode.
        this.connect('clicked', () => {
            const anc = this._state.anc;
            this._setAnc(anc && anc !== 'off' ? 'off' : this._lastMode);
        });
        this.menu.connect('open-state-changed', (_m, open) => {
            if (open)
                this._call('Refresh');
        });

        this._signalId = Gio.DBus.session.signal_subscribe(
            null, IFACE, 'StateChanged', OBJECT_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => this._update(params.recursiveUnpack()[0]));
        // AUTO_START launches redmibudsd through D-Bus activation.
        this._watchId = Gio.bus_watch_name(Gio.BusType.SESSION, BUS_NAME, Gio.BusNameWatcherFlags.AUTO_START,
            () => this._call('GetState', null, r => this._update(r.recursiveUnpack()[0])),
            () => this._update({}));
    }

    /** Quick Settings opened: refresh if the shown values are old. */
    quickSettingsOpened() {
        const updated = this._state.updated ?? 0;
        if (this.visible && GLib.get_real_time() / 1e6 - updated > STALE_SECONDS)
            this._call('Refresh');
    }

    _setAnc(mode) {
        if (mode !== 'off')
            this._lastMode = mode;
        this._call('SetAnc', new GLib.Variant('(s)', [mode]));
    }

    _call(method, params = null, onReply = null) {
        Gio.DBus.session.call(BUS_NAME, OBJECT_PATH, IFACE, method, params, null,
            Gio.DBusCallFlags.NONE, -1, this._cancellable, (conn, res) => {
                try {
                    const r = conn.call_finish(res);
                    onReply?.(r);
                } catch (e) {
                    if (!e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        console.debug(`redmibuds: ${method}: ${e.message}`);
                }
            });
    }

    _update(st) {
        this._state = st;
        const link = st.link;
        this.visible = link !== undefined && link !== 'disconnected' && link !== 'not-paired';
        if (!this.visible)
            return;

        const anc = st.anc ?? '';
        if (anc === 'anc' || anc === 'transparency')
            this._lastMode = anc;
        this.checked = anc === 'anc' || anc === 'transparency';
        this.iconName = ICON;

        const bat = batteryText(st, true);
        let note = '';
        switch (st.apply) {
        case 'applying': note = t('Nastavuji…', 'Applying…'); break;
        case 'retrying': note = t('Zkouším znovu…', 'Retrying…'); break;
        case 'retrying-busy':
        case 'failed-busy': note = t('Obsazeno – aplikace v telefonu?', 'Busy – phone app open?'); break;
        case 'failed': note = t('Nepovedlo se nastavit', 'Could not apply'); break;
        case 'rejected-anc': note = t('Funguje jen s oběma sluchátky v uších', 'Needs both earbuds in'); break;
        case 'rejected': note = t('Sluchátka změnu odmítla', 'Rejected by the earbuds'); break;
        }
        if (!note && link === 'busy')
            note = t('Obsazeno – aplikace v telefonu?', 'Busy – phone app open?');

        this.subtitle = note || bat || modeLabel(anc);
        this.menu.setHeader(ICON, DEVICE, modeLabel(anc));
        this._battery.label.text = batteryText(st, false) || t('Baterie: zatím nenačteno', 'Battery: not read yet');
        for (const [mode, item] of Object.entries(this._modeItems))
            item.setOrnament(mode === anc ? PopupMenu.Ornament.CHECK : PopupMenu.Ornament.NONE);

        this._wear.visible = st['wear-detection'] !== undefined;
        if (this._wear.visible)
            this._wear.setToggleState(st['wear-detection']);

        this._status.label.text = note;
        this._status.visible = note !== '';
    }

    destroy() {
        this._cancellable.cancel();
        Gio.DBus.session.signal_unsubscribe(this._signalId);
        Gio.bus_unwatch_name(this._watchId);
        super.destroy();
    }
});

const BudsIndicator = GObject.registerClass(
class BudsIndicator extends SystemIndicator {
    _init() {
        super._init();
        this._toggle = new BudsToggle();
        this.quickSettingsItems.push(this._toggle);
    }
});

export default class RedmiBudsExtension extends Extension {
    enable() {
        this._indicator = new BudsIndicator();
        const qs = Main.panel.statusArea.quickSettings;
        qs.addExternalIndicator(this._indicator);
        this._qsOpenId = qs.menu.connect('open-state-changed', (_m, open) => {
            if (open)
                this._indicator._toggle.quickSettingsOpened();
        });
    }

    disable() {
        Main.panel.statusArea.quickSettings.menu.disconnect(this._qsOpenId);
        this._indicator.quickSettingsItems.forEach(i => i.destroy());
        this._indicator.destroy();
        this._indicator = null;
    }
}
