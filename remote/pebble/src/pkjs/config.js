// The settings page (Clay): where to pair. The code comes from Zellij ("Zellij Remote: Pair a
// device" in the command palette).
module.exports = [
  {
    type: 'heading',
    defaultValue: 'Zellij Remote'
  },
  {
    type: 'text',
    defaultValue: 'In Zellij, open the command palette and run <b>Zellij Remote: Pair a device</b>, ' +
      'then enter the server and code it shows.'
  },
  {
    type: 'section',
    items: [
      {
        type: 'input',
        messageKey: 'Server',
        label: 'Server',
        // (plain HTTP: the phone's JavaScript cannot trust Zellij Remote's own root CA, and what
        // goes through the server is end-to-end encrypted anyway; see remote/docs/TLS.md)
        defaultValue: 'http://34.27.220.175:8787',
        description: "The server's plain HTTP address, not the https:// one Zellij shows",
        attributes: { placeholder: 'http://34.27.220.175:8787', type: 'url' }
      },
      {
        type: 'input',
        messageKey: 'Code',
        label: 'Pairing code',
        attributes: { placeholder: 'ABCD-EFGH-JKMN-PQRS-TVWX-YZ23', autocapitalize: 'characters' }
      }
    ]
  },
  {
    type: 'section',
    items: [
      {
        type: 'toggle',
        messageKey: 'Unpair',
        label: 'Unpair this watch',
        defaultValue: false
      }
    ]
  },
  {
    type: 'submit',
    defaultValue: 'Save'
  }
];
