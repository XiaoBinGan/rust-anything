export const CHECKOUT_URL = {
  monthly: 'https://buy.polar.sh/polar_cl_mVSJpB2Cn6TcwQte35GHY7KsHXYdKBtKAyBFv4KnXyD',
  yearly: 'https://buy.polar.sh/polar_cl_wAK0QH27KzIcMSJSnz9z0pCnMd28KQs9PMidj10tzHm',
}
export const MCP_URL = 'https://mcp.rustanything.ai/mcp'
export const PORTAL_URL = 'https://polar.sh/rust-anything/portal'

export const PRO = { monthly: 19, yearly: 190 }
export const LAUNCH = { code: 'XMAS9', monthly: 9 }
export const TEAM_SEAT = { monthly: 25 }

// Public facts only. License verification and paid tools stay on the Pro service.
export const PLANS = {
  currency: 'USD',
  url: 'https://rustanything.ai/pro',
  free: { name: 'Rust Anything CLI', license: 'MIT', price: 0, url: 'https://rustanything.ai/docs/introduction/install' },
  pro: {
    name: 'Rust Anything Pro',
    terms: 'Renews until canceled. Open Polar to review the total and complete payment yourself.',
    monthly: { price: PRO.monthly, checkout: CHECKOUT_URL.monthly, promotion: {
      ...LAUNCH, terms: 'First 100 people who use the code. Monthly plan only. Retained while subscribed. Verify eligibility at Polar.',
    } },
    yearly: { price: PRO.yearly, checkout: CHECKOUT_URL.yearly },
  },
  team: { monthlyPerSeat: TEAM_SEAT.monthly, minSeats: 2, maxSeats: 25, sales: 'quote' },
  enterprise: { minSeats: 26, sales: 'quote' },
}

export function softwareOffers() {
  const { currency, url, pro } = PLANS
  return [
    {
      '@type': 'Product', '@id': url + '#plan-pro', name: pro.name, url,
      image: 'https://rustanything.ai/og/index.png', brand: { '@type': 'Brand', name: 'Rust Anything' },
      description: 'Optional subscription for migration skills and local security checks. ' + pro.terms,
      offers: (['monthly', 'yearly'] as const).map((period) => ({
        '@type': 'Offer', name: pro.name + ' ' + period, price: pro[period].price, priceCurrency: currency,
        url: pro[period].checkout, availability: 'https://schema.org/InStock',
        priceSpecification: { '@type': 'UnitPriceSpecification', price: pro[period].price,
          priceCurrency: currency, billingDuration: period === 'monthly' ? 'P1M' : 'P1Y' },
      })),
    },
    {
      '@type': 'Service', name: 'Rust Anything Team', url: url + '#plan-team',
      description: '2–25 seats. Request a quote by email.',
      offers: { '@type': 'Offer', name: 'Team per seat per month', url: url + '#plan-team',
        price: TEAM_SEAT.monthly, priceCurrency: currency },
    },
  ]
}
