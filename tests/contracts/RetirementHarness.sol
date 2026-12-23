// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// One contract plays a v1 perp, its factory and guard hook, the beacon
/// registry and the Safe, so retirement reads all resolve against it.
contract RetirementHarness {
    int88 public rate = 1;
    address public funding;
    bool public disabled;
    uint256 public nonce;
    bool public registered = true;
    bool public knownPerp = true;
    address public owner = address(this);

    function setRate(int88 value) external { rate = value; }
    function setRegistered(bool value) external { registered = value; }
    function setKnown(bool known) external { knownPerp = known; }
    function setOwner(address value) external { owner = value; }
    function setDisabled(bool value) external { disabled = value; }

    // v0 factory: never a member, so only the v1 check can claim the perp.
    function perps(address) external pure returns (bool) { return false; }
    // v1 factory and guard hook.
    function PERP_GUARD_HOOK() external view returns (address) { return address(this); }
    function poolId() external pure returns (bytes32) { return bytes32(uint256(1)); }
    function perps(bytes32) external view returns (address) { return knownPerp ? address(this) : address(0); }

    function modules() external view returns (address, address, address, address, address, address) {
        return (address(this), address(0), funding, address(0), address(0), address(0));
    }
    function rates() external view returns (int88, uint64, uint64, uint40, uint256) {
        return (rate, 1, 1, uint40(block.timestamp), 0);
    }
    function governor() external view returns (address) { return owner; }
    function abdicated(bytes4) external view returns (bool) { return disabled; }
    // v1 applies the module and refreshes the cached rate in one call.
    function setFundingModule(address module) external {
        require(msg.sender == owner && !disabled);
        funding = module;
        rate = 0;
    }
    // As a Safe, a 2-of-2 by default: steps are proposed, never executed here.
    uint256 public getThreshold = 2;
    function getOwners() external view returns (address[] memory owners) {
        owners = new address[](2);
        owners[0] = address(this);
        owners[1] = owner;
    }
    // v1 TVL cap: owner-only and lower-only. A capless harness plays a perp that
    // predates the cap, whose tvlCap() reverts.
    uint256 public cap = type(uint256).max;
    bool public capless;
    function setCapless(bool value) external { capless = value; }
    function tvlCap() external view returns (uint256) {
        require(!capless);
        return cap;
    }
    function lowerTvlCap(uint256 value) external {
        require(msg.sender == owner && value < cap);
        cap = value;
    }
    function isBeaconRegistered(address) external view returns (bool) { return registered; }
    function unregisterBeacon(address) external { require(msg.sender == owner); registered = false; }
}
