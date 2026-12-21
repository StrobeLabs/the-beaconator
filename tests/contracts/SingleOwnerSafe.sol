// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// A 1-of-1 Safe: runs a transaction only with its owner's signature over the Safe's
/// EIP-712 hash at the current nonce, as Safe v1.4.1 does.
contract SingleOwnerSafe {
    uint256 public constant getThreshold = 1;
    uint256 public nonce;
    address internal signer;
    uint256 internal immutable hashChainId;

    constructor(address signer_, uint256 hashChainId_) {
        signer = signer_;
        hashChainId = hashChainId_;
    }

    function getOwners() external view returns (address[] memory owners) {
        owners = new address[](1);
        owners[0] = signer;
    }

    function execTransaction(
        address to,
        uint256 value,
        bytes calldata data,
        uint8 operation,
        uint256,
        uint256,
        uint256,
        address,
        address,
        bytes calldata signatures
    ) external payable returns (bool success) {
        bytes32 hash = _hash(to, value, data, operation);
        bytes32 r = bytes32(signatures[0:32]);
        bytes32 s = bytes32(signatures[32:64]);
        require(ecrecover(hash, uint8(signatures[64]), r, s) == signer, "GS026");
        nonce++;
        (success,) = operation == 1 ? to.delegatecall(data) : to.call{value: value}(data);
        require(success, "GS013");
    }

    function _hash(address to, uint256 value, bytes calldata data, uint8 operation) internal view returns (bytes32) {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256("EIP712Domain(uint256 chainId,address verifyingContract)"), hashChainId, address(this)
            )
        );
        bytes memory head = abi.encode(
            keccak256(
                "SafeTx(address to,uint256 value,bytes data,uint8 operation,uint256 safeTxGas,uint256 baseGas,uint256 gasPrice,address gasToken,address refundReceiver,uint256 nonce)"
            ),
            to,
            value,
            keccak256(data),
            operation
        );
        bytes memory tail = abi.encode(uint256(0), uint256(0), uint256(0), address(0), address(0), nonce);
        return keccak256(abi.encodePacked(bytes2(0x1901), domain, keccak256(bytes.concat(head, tail))));
    }
}
