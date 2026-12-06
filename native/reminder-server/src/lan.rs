//! IPv4 desta máquina que o celular pode alcançar (`lan_addresses` do
//! `routers/sync.py`), os de rede privada primeiro.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, ToSocketAddrs, UdpSocket};

/// `IPv4Address.is_private` do Python 3.11.9 (a versão dos venvs do projeto).
pub fn is_private_py311(ip: Ipv4Addr) -> bool {
    const NETWORKS: [([u8; 4], u8); 14] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 29),
        ([192, 0, 0, 170], 31),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([240, 0, 0, 0], 4),
        ([255, 255, 255, 255], 32),
    ];
    let value = u32::from(ip);
    NETWORKS.iter().any(|(base, prefix)| {
        let mask = if *prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
        value & mask == u32::from(Ipv4Addr::from(*base)) & mask
    })
}

fn usable(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified())
}

/// Ordena como o Python: privados primeiro e, no empate, pelo texto do IP.
pub fn sort_addresses(addresses: impl IntoIterator<Item = Ipv4Addr>) -> Vec<String> {
    let unique: BTreeSet<Ipv4Addr> = addresses.into_iter().filter(|ip| usable(*ip)).collect();
    let mut sorted: Vec<Ipv4Addr> = unique.into_iter().collect();
    sorted.sort_by_key(|ip| (!is_private_py311(*ip), ip.to_string()));
    sorted.into_iter().map(|ip| ip.to_string()).collect()
}

pub fn lan_addresses() -> Vec<String> {
    let mut found = Vec::new();
    let hostname = gethostname::gethostname().to_string_lossy().into_owned();
    if let Ok(addresses) = (hostname.as_str(), 0).to_socket_addrs() {
        found.extend(addresses.filter_map(|address| match address.ip() {
            std::net::IpAddr::V4(ip) => Some(ip),
            std::net::IpAddr::V6(_) => None,
        }));
    }
    // Não envia nada: só descobre o IP da interface da rota padrão.
    if let Ok(probe) = UdpSocket::bind(("0.0.0.0", 0)) {
        if probe.connect(("10.255.255.255", 1)).is_ok() {
            if let Ok(std::net::SocketAddr::V4(local)) = probe.local_addr() {
                found.push(*local.ip());
            }
        }
    }
    sort_addresses(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privados_primeiro_e_ordem_de_texto() {
        let ips = ["26.223.119.146", "100.67.218.107", "192.168.1.4", "127.0.0.1", "169.254.1.1", "192.168.1.10"]
            .map(|ip| ip.parse::<Ipv4Addr>().unwrap());
        assert_eq!(
            sort_addresses(ips),
            vec!["192.168.1.10", "192.168.1.4", "100.67.218.107", "26.223.119.146"]
        );
    }

    #[test]
    fn tabela_do_python_3_11_9() {
        for (ip, private) in [
            ("100.64.0.1", false),
            ("192.0.0.9", false),
            ("198.18.0.1", true),
            ("172.31.0.1", true),
            ("172.32.0.1", false),
            ("10.1.2.3", true),
        ] {
            assert_eq!(is_private_py311(ip.parse().unwrap()), private, "{ip}");
        }
    }
}
