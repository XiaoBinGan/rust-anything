import { CHECKOUT_URL } from './pro.ts'

export const EVENT_TARGETS = ['pro', 'setup', 'checkout-monthly', 'checkout-yearly'] as const
export type EventTarget = (typeof EVENT_TARGETS)[number]

export const CLICK_COUNTER = `(function(){
var n=navigator;if(n.globalPrivacyControl||n.doNotTrack==="1"||!n.sendBeacon)return;
var checkout=${JSON.stringify({ [CHECKOUT_URL.monthly]: 'checkout-monthly', [CHECKOUT_URL.yearly]: 'checkout-yearly' })};
function count(e){
if(e.type==="auxclick"&&e.button!==1)return;
var a=e.target&&e.target.closest&&e.target.closest("a[href]");if(!a)return;
var here=location.pathname,to=checkout[a.href];
if(!to&&a.host===location.host&&a.pathname!==here)to=a.pathname==="/pro"?"pro":a.pathname==="/pro/setup"?"setup":"";
if(to)n.sendBeacon("/api/event",JSON.stringify({page:here,to:to}))}
document.addEventListener("click",count,true);document.addEventListener("auxclick",count,true);
})();`
