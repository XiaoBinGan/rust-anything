import { securityChecks } from '../../lib/proSecurity'
import { proSkills } from '../../lib/proSkills'
import Navbar from '../../components/site/Navbar' with { island: 'load' }
import WaitlistForm from '../../components/pro/WaitlistForm' with { island: 'visible' }
import Pricing from '../../components/pro/Pricing' with { island: 'load' }
import { PORTAL_URL } from '../../lib/pro'
import LookupDemo from '../../components/pro/LookupDemo'
import SampleVerdict from '../../components/pro/SampleVerdict'
import CheckoutExample from '../../components/pro/CheckoutExample'
import SecurityChecks from '../../components/pro/SecurityChecks' with { island: 'load' }
import SkillCatalog from '../../components/pro/SkillCatalog'
import Faq from '../../components/pro/Faq'
import Footer from '../../components/site/Footer'
import { messages } from '../../lib/i18n'
import { localizedNav } from '../../lib/nav'

const LOCALE = 'en'
const link = 'text-fg underline underline-offset-4 hover:text-rust'

export default function Pro() {
  const m = messages(LOCALE)
  return (
    <div className="min-h-screen bg-bg text-fg">
      <header className="sticky top-0 z-50 border-b border-line bg-bg/85 backdrop-blur-md">
        <Navbar currentPath="/pro" locale={LOCALE} ui={m.ui} nav={localizedNav(LOCALE)} />
      </header>
      <div className="px-5 pt-7 pb-16 sm:px-8 sm:pt-12">
        <main id="main-content" className="mx-auto max-w-6xl outline-none" tabIndex={-1}>
          <h1 className="max-w-5xl font-display text-[clamp(1.875rem,4vw,3.25rem)] leading-[1.08] font-semibold tracking-tight text-balance">
            Catch behavior changes in a Rust rewrite
          </h1>
          <p className="mt-3 mb-6 max-w-3xl text-base leading-relaxed text-muted sm:mb-8 sm:text-lg">
            Know the <a href="#worth-it" className={link}>likely speedup and token cost</a> before you start. Then work with{' '}
            <a href="#skills" className={link}>{proSkills.length} migration skills</a> and{' '}
            <a href="#security" className={link}>{securityChecks.length} local security checks</a>.
          </p>
          <Pricing />
          <section id="worth-it" aria-labelledby="worth-it-title" className="mt-12 grid items-start gap-7 border-t border-line pt-10 lg:grid-cols-[1fr_1.15fr] lg:gap-14">
            <div>
              <h2 id="worth-it-title" className="max-w-md font-display text-3xl leading-tight font-semibold tracking-tight text-balance sm:text-4xl">
                Is Rust worth it for your project?
              </h2>
              <p className="mt-4 max-w-xl text-base leading-relaxed text-muted">
                Run your real workload once. Pro turns the measurement into a verdict: keep the original, port these units, or not enough evidence yet.
              </p>
              <ul className="mt-5 max-w-xl space-y-2.5 text-[15px] leading-relaxed">
                <li><span className="font-medium text-fg">A realistic speedup range</span> <span className="text-muted">for each plan, below the measured ceiling, from recorded ports in your language.</span></li>
                <li><span className="font-medium text-fg">Token cost and pass rate</span> <span className="text-muted">from agent ports of similar size, so you know the budget before you start.</span></li>
                <li><span className="font-medium text-fg">Hot functions, a whole CLI app or an HTTP server.</span> <span className="text-muted">Whole apps add runtime startup and memory to the picture.</span></li>
                <li><span className="font-medium text-fg">Names stay local.</span> <span className="text-muted">Only refs like u1, numbers and public package names are sent.</span></li>
              </ul>
              <p className="mt-5 max-w-xl text-[15px] leading-relaxed text-muted">
                Start free: <code className="rounded bg-card px-1.5 py-0.5 text-[13px] text-fg">rust-anything worth-it . -- python3 bench.py</code> tells you when to keep the original.
              </p>
              <div className="mt-5 flex flex-wrap gap-x-6 gap-y-2 text-[15px] font-medium">
                <a href="/docs/concepts/worth-it" className={link}>How the verdict works</a>
                <a href="/docs/guides/rustify#assess-a-project" className={link}>Assess in Rustify</a>
              </div>
            </div>
            <figure>
              <img
                src="/brand/rustify-assess.gif"
                width={900}
                height={946}
                loading="lazy"
                alt="Rustify measuring a Python project, scoring it with Pro, then assessing it as a whole CLI app"
                className="w-full rounded-lg border border-line"
              />
              <figcaption className="mt-2 text-sm text-muted">Rustify's Assess page, rendered with sample data.</figcaption>
            </figure>
            <SampleVerdict />
          </section>
          <SecurityChecks />
          <div className="mt-12 grid items-start gap-7 border-t border-line pt-10 lg:grid-cols-[1fr_1.1fr] lg:gap-14">
            <div>
              <h2 className="max-w-md font-display text-3xl leading-tight font-semibold tracking-tight text-balance sm:text-4xl">
                What changes when you switch HTTP clients?
              </h2>
              <p className="mt-4 max-w-xl text-base leading-relaxed text-muted">
                Ask Pro for a Rust replacement for Axios. It recommends Reqwest and flags a difference that can change how your app handles a failed request.
              </p>
              <p className="mt-4 max-w-xl leading-relaxed text-muted">
                Compare the responses before and after the suggested fix, then run the same check locally.
              </p>
              <div className="mt-5 flex flex-wrap gap-x-6 gap-y-2 text-[15px] font-medium">
                <a href="#skills" className={link}>Explore all {proSkills.length} skills</a>
                <a href="#case-study" className={link}>See the checkout case study</a>
              </div>
            </div>
            <LookupDemo />
          </div>
          <CheckoutExample />
          <SkillCatalog />
          <div className="mt-12 grid items-start gap-x-16 border-t border-line lg:grid-cols-[1.8fr_1fr]">
            <Faq />
            <div className="mt-12 space-y-8 text-[15px] leading-relaxed text-muted">
              <section id="setup" aria-labelledby="after-title">
                <h2 id="after-title" className="font-display text-xl font-semibold text-fg">
                  After checkout
                </h2>
                <p className="my-3">
                  Get your license key from Polar. Configure your MCP client locally, then try a package lookup to
                  confirm access.
                </p>
                <div className="flex flex-wrap gap-x-5 gap-y-2">
                  <a href="/pro/setup" className={link}>
                    View setup steps
                  </a>
                  <a href={PORTAL_URL} className={link}>
                    Customer portal
                  </a>
                </div>
              </section>
              <section aria-labelledby="help-title">
                <h2 id="help-title" className="font-display text-xl font-semibold text-fg">
                  Questions about Pro?
                </h2>
                <p className="mt-3">
                  Rust Anything is built by{' '}
                  <a className={link} href="/about">
                    Erkam Yaman
                  </a>
                  . For product or billing questions, email{' '}
                  <a className={link} href="mailto:hello@rustanything.ai">
                    hello@rustanything.ai
                  </a>
                  . Leave out your license key.
                </p>
              </section>
              <details id="sell" className="group border-t border-line pt-5">
                <summary className="flex cursor-pointer justify-between py-2 font-medium text-fg">
                  Interested in selling skills?{' '}
                  <span aria-hidden="true" className="group-open:rotate-45">
                    +
                  </span>
                </summary>
                <p className="mb-4 text-sm">Join the free seller waitlist for an email when submissions open.</p>
                <noscript>
                  To join, email{' '}
                  <a className={link} href="mailto:hello@rustanything.ai?subject=Seller%20waitlist">
                    hello@rustanything.ai
                  </a>
                  .
                </noscript>
                <WaitlistForm
                  list="seller"
                  noteLabel="What do your skills do?"
                  notePlaceholder="Code review for Go, Terraform audits…"
                  button="Join the seller waitlist"
                  done="You’re on the seller waitlist. We’ll email you when submissions open."
                  secondary
                />
              </details>
            </div>
          </div>
        </main>
      </div>
      <Footer locale={LOCALE} />
    </div>
  )
}
