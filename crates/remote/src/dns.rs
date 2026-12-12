//! On Linux the list of raw nameservers can differ from the desktop's
//! working resolver (systemd-resolved, split DNS). Resolve relay and discovery
//! hosts through getaddrinfo. Retain iroh's native implementation for TXT.
use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::Pin,
    time::Duration,
};

type Lookup<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send + 'static>>;

#[derive(Debug, Default)]
struct System;

fn addresses<T: Send + 'static>(name: String, family: fn(IpAddr) -> Option<T>) -> Lookup<T> {
    Box::pin(async move {
        let resolved = tokio::net::lookup_host((name.as_str(), 0)).await;
        let hosts: Vec<T> = resolved
            .into_iter()
            .flatten()
            .filter_map(|addr| family(addr.ip()))
            .collect();
        let iter: BoxIter<T> = Box::new(hosts.into_iter());
        Ok(iter)
    })
}

impl Resolver for System {
    fn lookup_ipv4(&self, name: String) -> Lookup<Ipv4Addr> {
        addresses(name, |ip| match ip {
            IpAddr::V4(addr) => Some(addr),
            _ => None,
        })
    }
    fn lookup_ipv6(&self, name: String) -> Lookup<Ipv6Addr> {
        addresses(name, |ip| match ip {
            IpAddr::V6(addr) => Some(addr),
            _ => None,
        })
    }
    fn lookup_txt(&self, name: String) -> Lookup<TxtRecordData> {
        Box::pin(async move {
            let resolver = DnsResolver::new();
            let results = resolver.lookup_txt(name, Duration::from_secs(4)).await?;
            let records: BoxIter<TxtRecordData> = Box::new(results.collect::<Vec<_>>().into_iter());
            Ok(records)
        })
    }
    fn clear_cache(&self) {}
    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(System)
    }
}

pub(crate) fn internet() -> iroh::endpoint::Builder {
    iroh::Endpoint::builder(iroh::endpoint::presets::N0).dns_resolver(DnsResolver::custom(System))
}
