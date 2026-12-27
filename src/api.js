import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

function subscribe(eventName, handler) {
  let unlisten = null;
  let disposed = false;

  listen(eventName, (event) => {
    if (!disposed) {
      handler(event.payload);
    }
  })
    .then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    })
    .catch((err) => {
      console.error(`Failed listening to ${eventName}:`, err);
    });

  return () => {
    disposed = true;
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  };
}

export const api = {
  connect: (config) => invoke('ssh_connect', { config }),
  disconnect: () => invoke('ssh_disconnect'),
  getPendingHostKey: () => invoke('ssh_get_pending_host_key'),
  trustHostKey: (hostKey) => invoke('ssh_trust_host_key', { hostKey }),
  pickPrivateKey: () => invoke('ssh_pick_private_key'),
  listProfiles: () => invoke('profiles_list'),
  saveProfile: (profile) => invoke('profiles_save', { profile }),
  deleteProfile: (profileName) => invoke('profiles_delete', { profileName }),
  getProfileSecret: (profile) => invoke('profiles_get_secret', { profile }),
  saveProfileSecret: (profile, secret) => invoke('profiles_save_secret', { profile, secret }),
  deleteProfileSecret: (profile) => invoke('profiles_delete_secret', { profile }),
  startTerminal: () => invoke('terminal_start'),
  sendTerminal: (data) => invoke('terminal_send', { data }),
  resizeTerminal: (cols, rows) => invoke('terminal_resize', { cols, rows }),
  stopTerminal: () => invoke('terminal_stop'),
  onTerminalData: (handler) => subscribe('terminal:data', (text) => handler(text || '')),
  onTransferProgress: (handler) => subscribe('transfer:progress', (payload) => handler(payload || {})),
  listDir: (remotePath) => invoke('sftp_list', { remotePath }),
  readFile: (remotePath) => invoke('sftp_read_file', { remotePath }),
  writeFile: (remotePath, content) => invoke('sftp_write_file', { remotePath, content }),
  uploadTo: (remoteDir) => invoke('sftp_upload_to', { remoteDir }),
  downloadFrom: (remotePath) => invoke('sftp_download_from', { remotePath }),
  downloadManyFrom: (remotePaths) => invoke('sftp_download_many_from', { remotePaths }),
  renamePath: (fromPath, toPath) => invoke('sftp_rename_path', { fromPath, toPath }),
  deletePaths: (paths) => invoke('sftp_delete_paths', { paths })
};
