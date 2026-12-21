import { securityChecks } from '../../lib/proSecurity'
import { proSkills } from '../../lib/proSkills'
import { defineHead } from 'void'
import { LAUNCH } from '../../lib/pro'

export const head = defineHead(() => ({
  title: 'Pro: pricing, Rust speedup and token costs',
  meta: [
    {
      name: 'description',
      content: `Know the likely speedup and token cost before you port to Rust. ${proSkills.length} migration skills, ${securityChecks.length} security checks and crate lookups. From $${LAUNCH.monthly}/month.`,
    },
  ],
}))
