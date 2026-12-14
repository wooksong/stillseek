//! A chain selects groups of configured accounts, not individual API keys.

use crate::providers::ProviderId;

/// A built-in provider selector or a composition of selectors.
///
/// This trait is sealed. Pass a selector directly to [`crate::Builder::providers`]
/// or combine several with `.or_else()`.
pub trait Providers: sealed::Plan {}

impl<P: sealed::Plan> Providers for P {}

mod sealed {
    use super::ProviderId;

    pub trait Plan {
        fn append(self, order: &mut Vec<ProviderId>);
    }
}

/// Try `A` first, then `B` if the routing policy permits fallback.
///
/// An empty result or exhausted account can trigger fallback. Bad input,
/// rejected requests, cancellation and ledger errors still stop the operation.
/// This type stores only the selectors, never credentials.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct OrElse<A, B> {
    first: A,
    next: B,
}

impl<A: Providers, B: Providers> sealed::Plan for OrElse<A, B> {
    fn append(self, order: &mut Vec<ProviderId>) {
        self.first.append(order);
        self.next.append(order);
    }
}

impl<A: Providers, B: Providers> OrElse<A, B> {
    /// Append another fallback after both sides of this chain.
    pub fn or_else<C: Providers>(self, next: C) -> OrElse<Self, C> {
        OrElse { first: self, next }
    }
}

macro_rules! selectors {
    ($($name:ident => $id:ident),+ $(,)?) => {$(
        #[doc = concat!("Select all configured ", stringify!($name), " accounts.")]
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $name;

        impl $name {
            /// Select this provider without resolving credentials or doing IO.
            pub fn new() -> Self { Self }

            /// Try this provider before the next selector or chain.
            pub fn or_else<B: Providers>(self, next: B) -> OrElse<Self, B> {
                OrElse { first: self, next }
            }
        }

        impl sealed::Plan for $name {
            fn append(self, order: &mut Vec<ProviderId>) {
                order.push(ProviderId::$id);
            }
        }
    )+};
}

selectors! {
    Brave => Brave,
    Exa => Exa,
    Firecrawl => Firecrawl,
    Jina => Jina,
    Kagi => Kagi,
    Keenable => Keenable,
    Linkup => Linkup,
    Parallel => Parallel,
    SearXNG => Searxng,
    SerpApi => Serpapi,
    Serper => Serper,
    Tavily => Tavily,
}
