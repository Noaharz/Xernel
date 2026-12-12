#![no_std]

//! Xernel driver framework.
//!
//! Drivers in Xernel live in user space. This crate holds what several of
//! them share. Today that is the modern virtio-pci transport ([`virtio`],
//! since 0.51): the register layout every virtio 1.x device uses, found
//! through PCI capabilities and reached through one memory BAR, and the
//! split virtqueue.
//!
//! Since 0.53 drivers can wait on their device's interrupt ([`irq`]):
//! an `IrqHandler` cap turns the line into `Notification` bits. Hot restart stays a first-class concern:
//! a driver must leave its device so that the next instance can start over
//! (`Transport::reset`, `hw::pci_command` to stop bus mastering).

pub mod irq;
pub mod virtio;
