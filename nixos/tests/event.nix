# SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
# SPDX-License-Identifier: Apache-2.0
{
  self,
  lib,
  inputs,
  ...
}:
let
  tls = true;
  addrs = {
    audiovm = "192.168.101.2";
    adminvm = "192.168.101.10";
    appvm = "192.168.101.100";
  };
  adminConfig = {
    name = "admin-vm";
    addresses = [
      {
        name = "admin-vm";
        addr = addrs.adminvm;
        port = "9001";
        protocol = "tcp";
      }
    ];
  };
  admin = lib.head adminConfig.addresses;
in
{
  perSystem = _: {
    vmTests.tests.event = {
      module = {
        nodes = {
          adminvm =
            { ... }:
            {
              imports = [
                self.nixosModules.admin
                ./snakeoil/gen-test-certs.nix
              ];

              givc-tls-test = {
                inherit (admin) name;
                addresses = admin.addr;
              };

              networking.interfaces.eth1.ipv4.addresses = lib.mkOverride 0 [
                {
                  address = addrs.adminvm;
                  prefixLength = 24;
                }
              ];
              givc.admin = {
                enable = true;
                inherit (adminConfig) name addresses;
                tls.enable = tls;
                debug = false;
              };
            };

          audiovm =
            { pkgs, ... }:
            let
              inherit (import "${inputs.nixpkgs.outPath}/nixos/tests/ssh-keys.nix" pkgs)
                snakeOilPublicKey
                ;
            in
            {
              imports = [
                self.nixosModules.sysvm
                self.nixosModules.dbus
                ./snakeoil/gen-test-certs.nix
              ];

              # TLS parameter
              givc-tls-test = {
                name = "audio-vm";
                addresses = addrs.audiovm;
              };

              # Network
              networking.interfaces.eth1.ipv4.addresses = lib.mkOverride 0 [
                {
                  address = addrs.audiovm;
                  prefixLength = 24;
                }
              ];
              environment.systemPackages = [ pkgs.grpcurl ];

              # Setup users and keys
              users.mutableUsers = false;
              users.groups.users = { };
              users.users = {
                ghaf = {
                  isNormalUser = true;
                  group = "users";
                  uid = 1000;
                  openssh.authorizedKeys.keys = [ snakeOilPublicKey ];
                  linger = true;
                };
              };

              givc.sysvm = {
                enable = true;
                accessControl = {
                  enable = true;
                };
                network = {
                  admin.transport = lib.head adminConfig.addresses;
                  agent.transport = {
                    addr = addrs.audiovm;
                    name = "audio-vm";
                  };
                  tls.enable = tls;
                };
                capabilities = {
                  eventProxy = {
                    enable = true;
                    events = [
                      {
                        transport = {
                          name = "app-vm";
                          addr = addrs.appvm;
                          port = "9015";
                          protocol = "tcp";
                        };
                        producer.enable = true;
                        consumer.enable = false;
                        device = "joystick";
                      }
                    ];
                  };
                };
                debug = true;
              };
            };

          appvm =
            { pkgs, ... }:
            let
              inherit (import "${inputs.nixpkgs.outPath}/nixos/tests/ssh-keys.nix" pkgs)
                snakeOilPublicKey
                ;
            in
            {
              imports = [
                self.nixosModules.appvm
                self.nixosModules.dbus
                ./snakeoil/gen-test-certs.nix
              ];

              # TLS parameter
              givc-tls-test = {
                name = "app-vm";
                addresses = addrs.appvm;
              };

              # Network
              networking.interfaces.eth1.ipv4.addresses = lib.mkOverride 0 [
                {
                  address = addrs.appvm;
                  prefixLength = 24;
                }
              ];
              environment.systemPackages = [ pkgs.grpcurl ];

              # Setup users and keys
              users.mutableUsers = false;
              users.groups.users = { };
              users.users = {
                ghaf = {
                  isNormalUser = true;
                  group = "users";
                  uid = 1000;
                  openssh.authorizedKeys.keys = [ snakeOilPublicKey ];
                  extraGroups = [ "input" ]; # For virtual device enumeration
                  linger = true;
                };
              };

              # Required to register virtual device
              boot.initrd.kernelModules = [
                "uinput"
              ];

              # Add a udev rule for /dev/uinput
              services.udev.extraRules = ''
                KERNEL=="uinput", MODE="0666"
              '';

              givc.appvm = {
                enable = true;
                accessControl = {
                  enable = true;
                  # Keep this test policy local; revisit when proxy authorization tests have a dedicated VM fixture.
                  agentRules = [
                    {
                      permittedVms = [ "audio-vm" ];
                      permittedModules = [ "eventproxy" ];
                    }
                  ];
                };
                network = {
                  admin.transport = lib.head adminConfig.addresses;
                  agent.transport = {
                    addr = addrs.appvm;
                    name = "app-vm";
                  };
                  tls = {
                    enable = tls;
                    caCertPath = lib.mkForce "/etc/givc/ca-cert.pem";
                    certPath = lib.mkForce "/etc/givc/cert.pem";
                    keyPath = lib.mkForce "/etc/givc/key.pem";
                  };
                };
                capabilities = {
                  eventProxy = {
                    enable = true;
                    events = [
                      {
                        transport = {
                          name = "app-vm";
                          addr = addrs.appvm;
                          port = "9015";
                          protocol = "tcp";
                        };
                        producer.enable = false;
                        consumer.enable = true;
                        consumer.permittedSource = "audio-vm";
                      }
                    ];
                  };
                };
                debug = true;
              };
            };
        };

        testScript =
          { nodes, ... }:
          let
            grpcurl_cmd = "/run/current-system/sw/bin/grpcurl ";
            grpcurl_args =
              if tls then
                "-cacert ${nodes.appvm.givc.appvm.network.tls.caCertPath} -cert ${nodes.appvm.givc.appvm.network.tls.certPath} -key ${nodes.appvm.givc.appvm.network.tls.keyPath}"
              else
                "-plaintext";
            grpcurl_addr = "${(builtins.elemAt nodes.appvm.givc.appvm.capabilities.eventProxy.events 0).transport.addr}:${(builtins.elemAt nodes.appvm.givc.appvm.capabilities.eventProxy.events 0).transport.port}";
          in
          ''

            with subtest("boot_completed"):
              adminvm.wait_for_unit("multi-user.target")
              adminvm.wait_for_unit("givc-admin.service")
              audiovm.wait_for_unit("multi-user.target")
              appvm.wait_for_unit("multi-user.target")
              appvm.wait_until_succeeds(
                "grpcurl ${grpcurl_args} ${admin.addr}:${admin.port} admin.AdminService/QueryList"
              )

            with subtest("success_test_device_register"):
              audiovm.succeed("${grpcurl_cmd} -d \'{\"name\":\"joystick\", \"vendorId\":\"1118\", \"deviceId\":\"654\", \"deviceType\":\"joystick\"}\' ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.RegisterDevice")

            with subtest("success_tests_input_events"):
              # Simulate gamepad Top face button (BUTTON_Y) press
              audiovm.succeed("${grpcurl_cmd} -d '{\"type\":\"1\",\"code\":\"308\",\"value\":\"1\"}'  ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.StreamEvents")

              # Simulate gamepad Bottom face button (BUTTON_A) press
              audiovm.succeed("${grpcurl_cmd} -d '{\"type\":\"1\",\"code\":\"304\",\"value\":\"1\"}'  ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.StreamEvents")

              # Simulate gamepad Button Start press
              audiovm.succeed("${grpcurl_cmd} -d '{\"type\":\"1\",\"code\":\"315\",\"value\":\"1\"}'  ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.StreamEvents")

            with subtest("failure_tests_device_register"):
              audiovm.fail("${grpcurl_cmd}  ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.RegisterDevice")
              audiovm.fail("${grpcurl_cmd} -d \'{\"name\":\"wireless keyboard\", \"vendorId\":\"1118\", \"deviceId\":\"654\", \"deviceType\":\"keyboard\"}\' ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.RegisterDevice")

            with subtest("authenticated_but_unpermitted_event_peer_is_denied"):
              (exit_code, output) = appvm.execute(
                "${grpcurl_cmd} ${grpcurl_args} ${grpcurl_addr} eventproxy.EventService.RegisterDevice 2>&1"
              )
              assert exit_code != 0, f"Cedar should deny app VM event proxy access: {output}"
              assert "PermissionDenied" in output, f"Expected Cedar PermissionDenied, got: {output}"
          '';
      };
    };
  };
}
