## Default Permission

Allows the page's handshake and replies. They only do something with the `agent` feature and from the webviews in the plugin's list (by default, `main`). Does not include `allow-confirm` (the native `confirm` dialog) or `allow-log`: grant those separately.

#### This default permission set includes the following:

- `allow-hello`
- `allow-respond`

## Permission Table

<table>
<tr>
<th>Identifier</th>
<th>Description</th>
</tr>


<tr>
<td>

`ui-sdk:allow-hello`

</td>
<td>

Enables the hello command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:deny-hello`

</td>
<td>

Denies the hello command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:allow-log`

</td>
<td>

Enables the log command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:deny-log`

</td>
<td>

Denies the log command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:allow-respond`

</td>
<td>

Enables the respond command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:deny-respond`

</td>
<td>

Denies the respond command without any pre-configured scope.

</td>
</tr>

<tr>
<td>

`ui-sdk:allow-confirm`

</td>
<td>

Allows `confirm`, the native dialog with which `allow` asks the person, and `dismiss`, which closes it when the call aborts.

</td>
</tr>

<tr>
<td>

`ui-sdk:deny-confirm`

</td>
<td>

Denies `confirm` and `dismiss`.

</td>
</tr>
</table>
