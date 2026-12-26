// Answers cookie banners. Runs in every frame, in a world of its own that the page cannot reach.
// flk sends the rules and runs the small checks that need the page's own world, see src/cookies.rs.
import AutoConsent from 'autoconsent/lib/web';
import { AutoConsentHeuristicCMP } from 'autoconsent/lib/cmps/base';
import SourcePoint from 'autoconsent/lib/cmps/sourcepoint-frame';
import { getPotentialPopups } from 'autoconsent/lib/heuristics';
import { hasHeuristicPatterns } from 'autoconsent/lib/heuristic-detect';
import type { PopupData } from 'autoconsent/lib/types';
import sites from './sites.json';

declare const flkCookies: undefined | ((message: string) => void);

/* autoconsent can only reject banners that it has no rule for, and some of its rules for accepting are
   out of date. This finds the button by its label. */
const agree = (popup: PopupData) => {
    const named = (kind: string) => popup.buttons.filter((button) => button.regexClassification === kind);
    const accept = named('accept');
    return accept.find((button) => /\b(all|alle[ns]?)\b/i.test(button.text)) ?? accept[0] ?? named('acknowledge')[0];
};
const banners = () => getPotentialPopups().filter((popup) => hasHeuristicPatterns(popup.text, 'popup') && agree(popup));
const unknown = AutoConsentHeuristicCMP.prototype;
const { detectCmp } = unknown;
unknown.detectCmp = async function () {
    if (this.autoconsent.config.autoAction !== 'optIn') return detectCmp.call(this);
    this.popups = banners();
    return this.popups.length > 0;
};
unknown.optIn = async function () {
    const button = agree(this.popups[0]);
    return button ? this.clickElement(button.element) : false;
};

/* The rule leaves "agree or pay" alone, because nothing can be rejected there. */
const { detectPopup } = SourcePoint.prototype;
SourcePoint.prototype.detectPopup = async function () {
    if (this.autoconsent.config.autoAction !== 'optIn') return detectPopup.call(this);
    return this.waitForElement('.sp_choice_type_11,.sp_choice_type_ACCEPT_ALL', 5000);
};

class Consent extends AutoConsent {
    async doOptIn() {
        const rule = this.foundCmp;
        if (rule && !(rule instanceof AutoConsentHeuristicCMP)) {
            const follow = rule.optIn.bind(rule);
            rule.optIn = async () => {
                await follow().catch(() => false);
                // Only a banner that is gone has been answered.
                for (let clicked = false, i = 0; i < 16; i++) {
                    await this.domActions.wait(500);
                    if (!(await rule.detectPopup())) return true;
                    if (i === 0) this.undoPrehide();
                    const popup = clicked ? undefined : banners()[0];
                    if (popup) clicked = await this.domActions.clickElement(agree(popup)!.element);
                }
                return false;
            };
        }
        return super.doOptIn();
    }
}

if (/^https?:$/.test(location.protocol) && location.hostname !== 'flk.invalid') {
    // The binding arrives a moment after the page has started.
    const send = async (message: object): Promise<void> => {
        if (typeof flkCookies !== 'function') return void setTimeout(send, 50, message);
        flkCookies(JSON.stringify(message));
    };
    const consent = new Consent(async (message) => {
        if (message.type === 'init') {
            const top = window.top === window;
            const rules = top ? sites.flatMap((pattern, i) => (location.href.match(pattern) ? [i] : [])) : [];
            await send({ type: 'init', top, rules });
        } else if (['eval', 'popupFound', 'optOutResult', 'optInResult'].includes(message.type)) {
            await send(message);
        }
    });
    Object.assign(globalThis, { flkConsent: (message: any) => void consent.receiveMessageCallback(message) });
}
